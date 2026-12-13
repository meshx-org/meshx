//! Runs drivers: the components that render a manifest's resources and
//! workloads for a deployment target, under the `meshx:driver@0.1.0` contract
//! in `wit/driver`.
//!
//! A driver runs here as it runs on a platform:
//!
//! - Every call gets a fresh instance. Nothing survives between calls except
//!   what the request carries (`state` and `shared`).
//! - A render driver may import `wasi:logging` and interfaces that only define
//!   types. Beyond those, it gets deterministic stand-ins for the WASI
//!   interfaces some toolchains import on their own: `wasi:random` seeded with
//!   a fixed value, `wasi:clocks` fixed at the Unix epoch, and an empty
//!   `wasi:cli/environment`. A driver that imports anything else is refused
//!   when it loads, before it runs.
//! - Each call has a time limit and each instance a memory limit, so a driver
//!   that loops or allocates without end fails its call instead of hanging the
//!   CLI.
//!
//! Provision drivers, which also import `wasi:http/client`, run where a
//! platform's credentials are, and are refused here.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use anyhow::{Context as _, anyhow, bail};
use wash_runtime::wasmtime::component::types::ComponentItem;
use wash_runtime::wasmtime::component::{Component, HasSelf, Linker, ResourceTable};
use wash_runtime::wasmtime::{self, Config, Engine, ResourceLimiter, Store};
use wasmtime_wasi::{WasiCtx, WasiCtxBuilder, WasiCtxView, WasiView};

mod bindings {
    wash_runtime::wasmtime::component::bindgen!({
        path: "wit/driver",
        world: "meshx:driver/render-driver",
        exports: { default: async },
        wasmtime_crate: wash_runtime::wasmtime,
    });
}

use bindings::{RenderDriver, RenderDriverPre};

/// The types a platform and a driver exchange (`meshx:driver/types`).
pub use bindings::meshx::driver::types;
/// The level of a driver's log message (`wasi:logging/logging`).
pub use bindings::wasi::logging::logging::Level as LogLevel;

/// The interfaces with functions that a render driver may import, without
/// their versions: the `render-driver` world's own, then the stand-ins.
const ALLOWED_IMPORTS: &[&str] = &[
    "wasi:logging/logging",
    "wasi:random/random",
    "wasi:random/insecure",
    "wasi:random/insecure-seed",
    // 0.2 has `wall-clock`, 0.3 `system-clock`. 0.2's `monotonic-clock`
    // also imports `wasi:io/poll`, which is refused.
    "wasi:clocks/wall-clock",
    "wasi:clocks/system-clock",
    "wasi:clocks/monotonic-clock",
    "wasi:cli/environment",
];

/// The import that makes a component a provision driver.
const PROVISION_IMPORT: &str = "wasi:http/client";

/// How often the time limit is checked.
const TICK: Duration = Duration::from_millis(10);

/// The most log messages kept from one call, and the most bytes of each.
const MAX_LOG_MESSAGES: usize = 1_000;
const MAX_LOG_MESSAGE_BYTES: usize = 8 * 1024;

/// The limits each driver call runs under.
#[derive(Clone, Copy, Debug)]
pub struct Limits {
    /// How long one call may take, from instantiation to its result.
    pub timeout: Duration,
    /// The most linear memory one call may use, over all of its memories
    /// together, in bytes.
    pub max_memory_bytes: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            timeout: Duration::from_secs(30),
            max_memory_bytes: 256 * 1024 * 1024,
        }
    }
}

/// A message a driver logged.
#[derive(Clone, Debug)]
pub struct LogRecord {
    /// The name the driver was loaded under.
    pub driver: String,
    pub level: LogLevel,
    pub context: String,
    pub message: String,
}

/// Receives each message a driver logs, as it is logged.
pub type LogSink = Arc<dyn Fn(&LogRecord) + Send + Sync>;

/// The default sink: each message as a `tracing` event.
fn trace_log(record: &LogRecord) {
    let LogRecord {
        driver,
        level,
        context,
        message,
    } = record;
    match level {
        LogLevel::Trace => tracing::trace!(target: "meshx::driver", driver, context, "{message}"),
        LogLevel::Debug => tracing::debug!(target: "meshx::driver", driver, context, "{message}"),
        LogLevel::Info => tracing::info!(target: "meshx::driver", driver, context, "{message}"),
        LogLevel::Warn => tracing::warn!(target: "meshx::driver", driver, context, "{message}"),
        LogLevel::Error | LogLevel::Critical => {
            tracing::error!(target: "meshx::driver", driver, context, "{message}")
        }
    }
}

/// Loads drivers and runs their calls.
///
/// One host compiles every driver with the same engine, so drivers can be
/// loaded once and called many times.
pub struct DriverHost {
    engine: Engine,
    linker: Linker<State>,
    limits: Limits,
    log: LogSink,
    ticker: Arc<Ticker>,
}

/// Keeps the epoch thread running. The host and every driver it loaded hold
/// one, so a driver's deadline keeps counting after its host is dropped.
struct Ticker(Arc<AtomicBool>);

impl Drop for Ticker {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Relaxed);
    }
}

impl DriverHost {
    /// Create a host whose calls run under `limits`, logging through `tracing`.
    pub fn new(limits: Limits) -> anyhow::Result<Self> {
        let mut config = Config::new();
        config.wasm_component_model_async(true);
        config.epoch_interruption(true);
        let engine = Engine::new(&config).map_err(|e| anyhow!("{e:?}"))?;

        let mut linker = Linker::new(&engine);
        // Everything WASI offers is linked, but the deterministic context
        // below backs it, and `check_imports` refuses a driver that imports
        // more than the contract allows before it is instantiated.
        wasmtime_wasi::p2::add_to_linker_async(&mut linker)
            .map_err(|e| anyhow!("{e:?}"))
            .context("failed to link WASI 0.2")?;
        wasmtime_wasi::p3::add_to_linker(&mut linker)
            .map_err(|e| anyhow!("{e:?}"))
            .context("failed to link WASI 0.3")?;
        RenderDriver::add_to_linker::<_, HasSelf<_>>(&mut linker, |state| state)
            .map_err(|e| anyhow!("{e:?}"))
            .context("failed to link the render-driver world")?;

        // Calls are timed by epochs; the thread stops when the host and all
        // of its drivers are dropped.
        let ticking_flag = Arc::new(AtomicBool::new(true));
        let running = Arc::clone(&ticking_flag);
        let ticking = engine.clone();
        std::thread::Builder::new()
            .name("meshx-driver-epoch".into())
            .spawn(move || {
                while running.load(Ordering::Relaxed) {
                    std::thread::sleep(TICK);
                    ticking.increment_epoch();
                }
            })
            .context("failed to start the driver timer")?;

        Ok(Self {
            engine,
            linker,
            limits,
            log: Arc::new(trace_log),
            ticker: Arc::new(Ticker(ticking_flag)),
        })
    }

    /// Send the messages drivers log to `sink` instead of `tracing`.
    #[must_use]
    pub fn with_log_sink(mut self, sink: LogSink) -> Self {
        self.log = sink;
        self
    }

    /// Load a driver from a component file, named after the file.
    pub async fn load_file(&self, path: impl AsRef<std::path::Path>) -> anyhow::Result<Driver> {
        let path = path.as_ref();
        let bytes = tokio::fs::read(path)
            .await
            .with_context(|| format!("failed to read driver {}", path.display()))?;
        let name = path.file_stem().map_or_else(
            || path.display().to_string(),
            |s| s.to_string_lossy().into_owned(),
        );
        self.load(name, bytes).await
    }

    /// Compile a driver component and check what it imports.
    pub async fn load(&self, name: impl Into<String>, bytes: Vec<u8>) -> anyhow::Result<Driver> {
        let name = name.into();
        let engine = self.engine.clone();
        // Compiling takes long enough to keep it off the async threads.
        let component = tokio::task::spawn_blocking(move || Component::new(&engine, &bytes))
            .await
            .context("the driver compiler stopped")?
            .map_err(|e| anyhow!("{e:?}"))
            .with_context(|| format!("driver `{name}` is not a valid component"))?;

        let type_only = check_imports(&self.engine, &component)
            .with_context(|| format!("driver `{name}` can't run here"))?;

        // An interface that only defines types needs no implementation, but
        // the linker still needs an instance by that name.
        let mut linker = self.linker.clone();
        for interface in type_only {
            linker.instance(&interface).map_err(|e| anyhow!("{e:?}"))?;
        }
        let pre = linker
            .instantiate_pre(&component)
            .and_then(RenderDriverPre::new)
            .map_err(|e| anyhow!("{e:?}"))
            .with_context(|| {
                format!("driver `{name}` does not export meshx:driver/driver@0.1.0")
            })?;

        Ok(Driver {
            name,
            pre,
            limits: self.limits,
            log: Arc::clone(&self.log),
            _ticker: Arc::clone(&self.ticker),
        })
    }
}

/// Refuse a component that imports what a render driver may not, and return
/// the imported interfaces that only define types.
fn check_imports(engine: &Engine, component: &Component) -> anyhow::Result<Vec<String>> {
    let mut type_only = Vec::new();
    let mut refused = Vec::new();
    let mut provision = false;
    for (name, item) in component.component_type().imports(engine) {
        let unversioned = name.split_once('@').map_or(name, |(name, _)| name);
        match item.ty {
            ComponentItem::ComponentInstance(instance) => {
                let has_functions = instance
                    .exports(engine)
                    .any(|(_, item)| matches!(item.ty, ComponentItem::ComponentFunc(_)));
                if !has_functions {
                    type_only.push(name.to_string());
                } else if unversioned == PROVISION_IMPORT {
                    provision = true;
                } else if !ALLOWED_IMPORTS.contains(&unversioned) {
                    refused.push(name.to_string());
                }
            }
            ComponentItem::Type(_) => {}
            _ => refused.push(name.to_string()),
        }
    }
    if provision {
        bail!(
            "it imports {PROVISION_IMPORT}, so it is a provision driver; meshx runs render drivers only"
        );
    }
    if !refused.is_empty() {
        bail!(
            "a render driver may import only wasi:logging, wasi:random, wasi:clocks, \
             wasi:cli/environment and interfaces that only define types, but it imports {}. \
             Build it for wasm32-unknown-unknown, not a WASI target",
            refused.join(", ")
        );
    }
    Ok(type_only)
}

/// A loaded driver. Each call runs in a fresh instance.
pub struct Driver {
    name: String,
    pre: RenderDriverPre<State>,
    limits: Limits,
    log: LogSink,
    _ticker: Arc<Ticker>,
}

impl Driver {
    /// The name the driver was loaded under.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Call `describe`.
    pub async fn describe(&self) -> anyhow::Result<types::Capabilities> {
        let (mut store, driver) = self.instantiate().await?;
        let call = driver.meshx_driver_driver().call_describe(&mut store);
        self.finish(
            "describe",
            tokio::time::timeout(self.limits.timeout, call)
                .await
                .map(Ok),
        )
    }

    /// Call `provision`. The outer error is the call failing; the inner one is
    /// the driver's answer.
    pub async fn provision(
        &self,
        request: types::ProvisionRequest,
    ) -> anyhow::Result<Result<types::ProvisionResult, types::DriverError>> {
        let (mut store, driver) = self.instantiate().await?;
        let api = driver.meshx_driver_driver();
        let call =
            store.run_concurrent(async |accessor| api.call_provision(accessor, request).await);
        self.finish(
            "provision",
            tokio::time::timeout(self.limits.timeout, call).await,
        )
    }

    /// Call `deprovision`.
    pub async fn deprovision(
        &self,
        request: types::DeprovisionRequest,
    ) -> anyhow::Result<Result<types::DeprovisionResult, types::DriverError>> {
        let (mut store, driver) = self.instantiate().await?;
        let api = driver.meshx_driver_driver();
        let call =
            store.run_concurrent(async |accessor| api.call_deprovision(accessor, request).await);
        self.finish(
            "deprovision",
            tokio::time::timeout(self.limits.timeout, call).await,
        )
    }

    /// Call `health`.
    pub async fn health(
        &self,
        request: types::HealthRequest,
    ) -> anyhow::Result<Result<types::HealthState, types::DriverError>> {
        let (mut store, driver) = self.instantiate().await?;
        let api = driver.meshx_driver_driver();
        let call = store.run_concurrent(async |accessor| api.call_health(accessor, request).await);
        self.finish(
            "health",
            tokio::time::timeout(self.limits.timeout, call).await,
        )
    }

    async fn instantiate(&self) -> anyhow::Result<(Store<State>, RenderDriver)> {
        let limits = StoreBudget::new(self.limits.max_memory_bytes);
        let state = State {
            wasi: deterministic_wasi(),
            table: ResourceTable::new(),
            limits,
            driver: self.name.clone(),
            log: Arc::clone(&self.log),
            logged: 0,
        };
        let mut store = Store::new(self.pre.engine(), state);
        store.limiter(|state| &mut state.limits);
        // The whole call, instantiation included, shares one deadline.
        let ticks = self
            .limits
            .timeout
            .as_millis()
            .div_ceil(TICK.as_millis())
            .max(1);
        store.set_epoch_deadline(u64::try_from(ticks).unwrap_or(u64::MAX));
        store.epoch_deadline_trap();
        let driver = self
            .pre
            .instantiate_async(&mut store)
            .await
            .map_err(|e| self.call_error("instantiate", e))?;
        Ok((store, driver))
    }

    /// Flatten a call's layers: the time limit, then wasmtime's two.
    fn finish<T>(
        &self,
        op: &str,
        result: Result<wasmtime::Result<wasmtime::Result<T>>, tokio::time::error::Elapsed>,
    ) -> anyhow::Result<T> {
        match result {
            Err(_) => Err(self.timed_out(op)),
            Ok(Err(e)) | Ok(Ok(Err(e))) => Err(self.call_error(op, e)),
            Ok(Ok(Ok(value))) => Ok(value),
        }
    }

    fn timed_out(&self, op: &str) -> anyhow::Error {
        anyhow!(
            "driver `{}` didn't finish `{op}` within {:?}",
            self.name,
            self.limits.timeout
        )
    }

    fn call_error(&self, op: &str, error: wasmtime::Error) -> anyhow::Error {
        if matches!(
            error.downcast_ref::<wasmtime::Trap>(),
            Some(wasmtime::Trap::Interrupt)
        ) {
            return self.timed_out(op);
        }
        anyhow!("{error:?}").context(format!("driver `{}` failed in `{op}`", self.name))
    }
}

/// The WASI context every driver call runs with: no environment, arguments,
/// preopens, network or stdio; fixed randomness; clocks at the Unix epoch.
fn deterministic_wasi() -> WasiCtx {
    // A fixed sequence long enough not to repeat within a typical draw.
    let mut seed = 0x6d65_7368_785f_6472_u64;
    let bytes = (0..4096)
        .map(|_| {
            // splitmix64
            seed = seed.wrapping_add(0x9e37_79b9_7f4a_7c15);
            let mut z = seed;
            z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
            (z ^ (z >> 31)) as u8
        })
        .collect::<Vec<u8>>();
    WasiCtxBuilder::new()
        .secure_random(wasmtime_wasi::random::Deterministic::new(bytes.clone()))
        .insecure_random(wasmtime_wasi::random::Deterministic::new(bytes))
        .insecure_random_seed(0)
        .wall_clock(Epoch)
        .monotonic_clock(Epoch)
        .allow_tcp(false)
        .allow_udp(false)
        .allow_ip_name_lookup(false)
        .build()
}

/// A clock that stays at the Unix epoch.
struct Epoch;

impl wasmtime_wasi::HostWallClock for Epoch {
    fn resolution(&self) -> Duration {
        Duration::from_nanos(1)
    }
    fn now(&self) -> Duration {
        Duration::ZERO
    }
}

impl wasmtime_wasi::HostMonotonicClock for Epoch {
    fn resolution(&self) -> u64 {
        1
    }
    fn now(&self) -> u64 {
        0
    }
}

/// Instances, memories and tables one call's store may create. A component
/// needs a handful of each; the bytes are what `Limits` bounds.
const MAX_INSTANCES: usize = 1_000;
const MAX_MEMORIES: usize = 100;
const MAX_TABLES: usize = 100;
/// Table elements over all of a call's tables.
const MAX_TABLE_ELEMENTS: usize = 1_000_000;

/// What one call's store may grow to, counted over all of its memories and
/// tables: wasmtime's own limits apply to each one separately.
struct StoreBudget {
    max_memory_bytes: usize,
    memory_bytes: usize,
    table_elements: usize,
}

impl StoreBudget {
    fn new(max_memory_bytes: usize) -> Self {
        Self {
            max_memory_bytes,
            memory_bytes: 0,
            table_elements: 0,
        }
    }
}

impl ResourceLimiter for StoreBudget {
    // Called with `current` 0 when a memory or table is created, so the
    // totals always include every one that exists.
    fn memory_growing(
        &mut self,
        current: usize,
        desired: usize,
        _maximum: Option<usize>,
    ) -> wasmtime::Result<bool> {
        let total = (self.memory_bytes.saturating_sub(current)).saturating_add(desired);
        if total > self.max_memory_bytes {
            wasmtime::bail!(
                "the driver's memory would grow to {total} bytes, past its limit of {}",
                self.max_memory_bytes
            );
        }
        self.memory_bytes = total;
        Ok(true)
    }

    fn table_growing(
        &mut self,
        current: usize,
        desired: usize,
        _maximum: Option<usize>,
    ) -> wasmtime::Result<bool> {
        let total = (self.table_elements.saturating_sub(current)).saturating_add(desired);
        if total > MAX_TABLE_ELEMENTS {
            wasmtime::bail!(
                "the driver's tables would grow to {total} elements, past {MAX_TABLE_ELEMENTS}"
            );
        }
        self.table_elements = total;
        Ok(true)
    }

    fn instances(&self) -> usize {
        MAX_INSTANCES
    }

    fn memories(&self) -> usize {
        MAX_MEMORIES
    }

    fn tables(&self) -> usize {
        MAX_TABLES
    }
}

struct State {
    wasi: WasiCtx,
    table: ResourceTable,
    limits: StoreBudget,
    driver: String,
    log: LogSink,
    logged: usize,
}

impl WasiView for State {
    fn ctx(&mut self) -> WasiCtxView<'_> {
        WasiCtxView {
            ctx: &mut self.wasi,
            table: &mut self.table,
        }
    }
}

impl bindings::meshx::driver::types::Host for State {}

impl bindings::wasi::logging::logging::Host for State {
    fn log(&mut self, level: LogLevel, context: String, mut message: String) {
        self.logged += 1;
        if self.logged > MAX_LOG_MESSAGES {
            if self.logged == MAX_LOG_MESSAGES + 1 {
                (self.log)(&LogRecord {
                    driver: self.driver.clone(),
                    level: LogLevel::Warn,
                    context: String::new(),
                    message: format!("dropping messages after the first {MAX_LOG_MESSAGES}"),
                });
            }
            return;
        }
        if message.len() > MAX_LOG_MESSAGE_BYTES {
            let mut end = MAX_LOG_MESSAGE_BYTES;
            while !message.is_char_boundary(end) {
                end -= 1;
            }
            message.truncate(end);
            message.push('…');
        }
        (self.log)(&LogRecord {
            driver: self.driver.clone(),
            level,
            context,
            message,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn imports(wat: &str) -> anyhow::Result<Vec<String>> {
        let host = DriverHost::new(Limits::default())?;
        let component =
            Component::new(&host.engine, wat::parse_str(wat)?).map_err(|e| anyhow!("{e:?}"))?;
        check_imports(&host.engine, &component)
    }

    #[test]
    fn interfaces_that_only_define_types_are_allowed() -> anyhow::Result<()> {
        let type_only = imports(
            r#"(component
                (import "example:shapes/types@0.1.0" (instance
                    (type $point (record (field "x" u32) (field "y" u32)))
                    (export "point" (type (eq $point)))))
                (import "wasi:logging/logging@0.1.0-draft" (instance
                    (export "log" (func (param "context" string))))))"#,
        )?;
        assert_eq!(type_only, ["example:shapes/types@0.1.0"]);
        Ok(())
    }

    #[test]
    fn the_stand_ins_are_allowed_at_any_version() -> anyhow::Result<()> {
        for name in [
            "wasi:random/random@0.2.6",
            "wasi:random/insecure-seed@0.3.0",
            "wasi:clocks/wall-clock@0.2.0",
            "wasi:clocks/system-clock@0.3.0",
            "wasi:cli/environment@0.2.3",
        ] {
            let wat = format!(r#"(component (import "{name}" (instance (export "f" (func)))))"#);
            assert!(imports(&wat).is_ok(), "{name}");
        }
        Ok(())
    }

    #[test]
    fn other_interfaces_with_functions_are_refused() {
        let error = imports(
            r#"(component
                (import "wasi:cli/stdout@0.2.0" (instance (export "get-stdout" (func (result u32)))))
                (import "wasi:io/poll@0.2.0" (instance (export "poll" (func)))))"#,
        )
        .unwrap_err();
        let message = format!("{error:#}");
        assert!(
            message.contains("wasi:cli/stdout@0.2.0, wasi:io/poll@0.2.0"),
            "{message}"
        );
        assert!(message.contains("wasm32-unknown-unknown"), "{message}");
    }

    #[test]
    fn provision_drivers_are_refused() {
        let error = imports(
            r#"(component (import "wasi:http/client@0.3.0" (instance (export "send" (func)))))"#,
        )
        .unwrap_err();
        assert!(
            format!("{error:#}").contains("provision driver"),
            "{error:#}"
        );
    }

    #[test]
    fn bare_function_imports_are_refused() {
        let error = imports(r#"(component (import "f" (func)))"#).unwrap_err();
        assert!(format!("{error:#}").contains("it imports f"), "{error:#}");
    }

    #[tokio::test]
    async fn a_component_without_the_driver_export_is_refused() -> anyhow::Result<()> {
        let host = DriverHost::new(Limits::default())?;
        let error = host
            .load("empty", wat::parse_str("(component)")?)
            .await
            .err()
            .expect("refused");
        assert!(
            format!("{error:#}").contains("does not export meshx:driver/driver@0.1.0"),
            "{error:#}"
        );
        Ok(())
    }
}
