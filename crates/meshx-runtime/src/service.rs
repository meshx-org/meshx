//! An app run as a wash **service** (spikes/wash-service/README.md): a
//! workload's one long-lived instance on a wash host, so wash's linker, its
//! WASI and `wasi:http` (its egress), and its restarts serve the app as they
//! serve the server's workloads.
//!
//! - A yel app is a reactor (it exports `app-component`, no `run`), as it
//!   must be to be composed into another app. The shell composes it with the
//!   **run adapter** ([`compose`]; `adapter/src/main.yel`), whose `run` makes
//!   the shell's calls on the app one at a time: `session.next` hands it the
//!   next, `session.done` ends it.
//! - The shell is a wash **plugin** ([`Shell`]) that serves the app's imports
//!   (`yel:ui`, `meshx:data`, `meshx:settings`, `meshx:realtime`,
//!   `meshx:query`) from the app's [`State`], which it keeps outside the
//!   instance, and the adapter's `meshx:shell/session`.
//! - If the app traps, wash starts it again with a fresh store: the call it
//!   trapped in ends, what it drew goes ([`AppDom::restart`]), and the adapter
//!   mounts it where it was (`session.resume`). After [`MAX_RESTARTS`] it
//!   stays stopped.
//!
//! [`AppDom::restart`]: crate::dom::AppDom::restart

use std::collections::{BTreeSet, HashSet};
use std::sync::Arc;

use anyhow::{Context as _, Result, anyhow, bail};
use parking_lot::Mutex;
use tokio::sync::{mpsc, oneshot, watch};
use wac_graph::types::{ItemKind, Package, Type};
use wac_graph::{CompositionGraph, EncodeOptions};
use wash_runtime::engine::ctx::SharedCtx;
use wash_runtime::engine::workload::WorkloadItem;
use wash_runtime::host::{HostApi, HostBuilder};
use wash_runtime::plugin::{HostPlugin, WitInterfaces};
use wash_runtime::types;
use wash_runtime::wit::{WitInterface, WitWorld};
use wasmtime::component::{Accessor, Val};

use crate::app::Turn;
use crate::host::{Bound, State, bindings};
use crate::{Command, Event, Intent, StoreLink, Update};

const ID: &str = "meshx-shell";
/// The adapter's import the app's `app-component` is wired to.
const APP: &str = "meshx:shell/app-component@0.1.0";
const SESSION: &str = "meshx:shell/session@0.1.0";
const RUN: &str = "wasi:cli/run@0.3.0";
/// How many times wash starts a trapped app again.
pub const MAX_RESTARTS: u64 = 3;

/// What the plugin serves: every import of an app's but WASI's and
/// `wasi:http`'s (wash's own), and the adapter's `session`.
const SERVED: &[&str] = &[
    "yel:ui/dom@0.2.0",
    "yel:ui/events@0.2.0",
    "yel:ui/content@0.2.0",
    "yel:ui/intents@0.2.0",
    "yel:ui/clipboard@0.2.0",
    "yel:ui/transfers@0.2.0",
    "meshx:data/handle@0.2.0",
    "meshx:data/handles@0.2.0",
    "meshx:settings/store@0.1.0",
    "meshx:realtime/types@0.1.0",
    "meshx:realtime/session@0.1.0",
    "meshx:query/schema@0.2.0",
    "meshx:query/store@0.2.0",
    SESSION,
];

/// The run adapter: `MESHX_RUN_ADAPTER`, else the one built in, which build.rs
/// builds from `adapter/src` when it finds yel.
pub fn adapter() -> Result<Vec<u8>> {
    const BUILT: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/run-adapter.wasm"));
    match std::env::var("MESHX_RUN_ADAPTER") {
        Ok(path) => std::fs::read(&path).with_context(|| format!("reading the run adapter {path}")),
        Err(_) if BUILT.is_empty() => {
            bail!("no run adapter: yel wasn't found when the shell was built; set MESHX_RUN_ADAPTER")
        }
        Err(_) => Ok(BUILT.to_vec()),
    }
}

/// An app composed with the run adapter.
pub struct Composed {
    pub bytes: Vec<u8>,
    /// What it imports that something has to provide: the app's and the
    /// adapter's, by name.
    pub imports: BTreeSet<String>,
    /// What it imports that declares only types (records, enums, variants;
    /// no function, no resource), which nothing provides: a browser runs
    /// such an app as it is, and wasmtime links it as it is. An app whose
    /// libraries leave one behind (Sheets' `meshx:formula/types`, with the
    /// engine that uses it composed in) would otherwise be refused by wash,
    /// as an interface no plugin serves.
    pub types_only: BTreeSet<String>,
}

/// Whether an import declares only types: nothing in it to provide.
fn types_only(types: &wac_graph::types::Types, item: &ItemKind) -> bool {
    match item {
        ItemKind::Instance(id) => types[*id]
            .exports
            .values()
            .all(|export| matches!(export, ItemKind::Type(ty) if !matches!(ty, Type::Resource(_)))),
        _ => false,
    }
}

/// The adapter and the app, as one component whose only export is `run`.
/// The app's `app-component` is found by name, under whichever package the
/// app exports it, and wired to the adapter by type. Whatever either
/// imports, the result imports.
pub fn compose(app: Vec<u8>, adapter: Vec<u8>) -> Result<Composed> {
    let mut graph = CompositionGraph::new();
    let app = Package::from_bytes("meshx:app", None, app, graph.types_mut())?;
    let adapter = Package::from_bytes("meshx:run-adapter", None, adapter, graph.types_mut())?;
    let world = |package: &Package| &graph.types()[package.ty()];
    let export = world(&app)
        .exports
        .keys()
        .find(|name| {
            name.split('@')
                .next()
                .is_some_and(|n| n.ends_with("/app-component"))
        })
        .context("not a yel app: it exports no app-component")?
        .clone();
    let mut imports = BTreeSet::new();
    let mut only_types = BTreeSet::new();
    for (name, item) in world(&app)
        .imports
        .iter()
        .chain(world(&adapter).imports.iter().filter(|(name, _)| *name != APP))
    {
        if types_only(graph.types(), item) {
            only_types.insert(name.clone());
        } else {
            imports.insert(name.clone());
        }
    }

    let app = graph.register_package(app)?;
    let adapter = graph.register_package(adapter)?;
    let app = graph.instantiate(app);
    let adapter = graph.instantiate(adapter);
    let component = graph.alias_instance_export(app, &export)?;
    graph.set_instantiation_argument(adapter, APP, component)?;
    let run = graph.alias_instance_export(adapter, RUN)?;
    graph.export(run, RUN)?;
    Ok(Composed {
        bytes: graph.encode(EncodeOptions::default())?,
        imports,
        types_only: only_types,
    })
}

/// A call the shell makes on the app: `session.command`.
#[derive(Debug)]
enum Call {
    Mount(Intent),
    Dispatch(u32, Event),
    SetIntent(Intent),
    Title,
    Unmount,
    /// Not the adapter's: `next` traps instead ([`crate::AppHandle::trap`]).
    Trap,
}

fn mounting(intent: &Intent) -> Val {
    Val::Record(vec![
        ("root".into(), Val::U32(crate::dom::ROOT)),
        ("intent".into(), intent.to_val()),
    ])
}

impl Call {
    fn to_val(&self) -> Val {
        let case =
            |name: &str, payload: Option<Val>| Val::Variant(name.into(), payload.map(Box::new));
        match self {
            Call::Mount(intent) => case("mount", Some(mounting(intent))),
            Call::Dispatch(handler, event) => case(
                "dispatch",
                Some(Val::Record(vec![
                    ("handler-id".into(), Val::U32(*handler)),
                    ("payload".into(), event.to_val()),
                ])),
            ),
            Call::SetIntent(intent) => case("set-intent", Some(intent.to_val())),
            Call::Title => case("title", None),
            Call::Unmount => case("unmount", None),
            Call::Trap => unreachable!("a trap is never handed to the adapter"),
        }
    }
}

/// How a call ended.
#[derive(Debug)]
enum Outcome {
    /// `session.done`.
    Done(Result<String, String>),
    /// The app trapped in it; wash starts it again.
    Restarted,
}

type Pending = (Call, oneshot::Sender<Outcome>);

/// What the shell keeps of the adapter's session, outside the instance, so a
/// restart doesn't lose it.
struct Link {
    /// The call the app is making, if any.
    in_flight: Option<oneshot::Sender<Outcome>>,
    /// What it was last mounted for.
    mounted: Option<Intent>,
    /// Whether `run` has started before: a second start is a restart.
    started: bool,
    /// Instances it may still have, this one included.
    lives: u64,
    /// Set once the last is gone, with why.
    gone: watch::Sender<Option<String>>,
}

/// The shell, as a wash host plugin: it serves an app's imports and its
/// adapter's session. One per host, a host per app.
pub(crate) struct Shell {
    state: Arc<Mutex<State>>,
    link: Arc<Mutex<Link>>,
    calls: Arc<tokio::sync::Mutex<mpsc::UnboundedReceiver<Pending>>>,
}

/// An instance's life: in its store's table, so it ends when wash drops the
/// store (the app trapped, or `run` returned).
struct Life {
    state: Arc<Mutex<State>>,
    link: Arc<Mutex<Link>>,
}

impl Drop for Life {
    fn drop(&mut self) {
        let mut link = self.link.lock();
        link.lives = link.lives.saturating_sub(1);
        // What the instance held is gone with it.
        {
            let mut state = self.state.lock();
            state.dom.restart();
            state.started.clear();
            state.clients = Default::default();
        }
        if let Some(reply) = link.in_flight.take() {
            let _ = reply.send(Outcome::Restarted);
        }
        if link.lives == 0 {
            let _ = link.gone.send(Some("the app stopped".into()));
        }
    }
}

/// The app's state, as the host functions reach it from wash's store.
fn bound(ctx: &mut SharedCtx) -> Bound {
    Bound(ctx.active_ctx.get_plugin_ref::<Shell>(ID).state.lock_arc())
}

#[async_trait::async_trait]
impl HostPlugin for Shell {
    fn id(&self) -> &'static str {
        ID
    }

    fn world(&self) -> WitWorld {
        WitWorld {
            imports: SERVED.iter().copied().map(WitInterface::from).collect(),
            exports: HashSet::new(),
        }
    }

    async fn on_workload_item_bind<'a>(
        &self,
        item: &mut WorkloadItem<'a>,
        _interfaces: WitInterfaces<'_>,
    ) -> Result<()> {
        // WASI 0.2's timezone, by the version the app's build imports.
        let engine = item.engine().clone();
        let zones: Vec<String> = item
            .component()
            .component_type()
            .imports(&engine)
            .map(|(name, _)| name)
            .filter(|name| name.starts_with("wasi:clocks/timezone@0.2."))
            .map(String::from)
            .collect();
        let linker = item.linker()?;
        for zone in &zones {
            crate::host::link_timezone_p2(linker, zone)?;
        }
        bindings::YelApp::add_to_linker::<_, crate::host::Binding>(linker, bound)?;
        crate::host::link_open_own(linker)?;
        crate::host::link_timezone(linker)?;
        crate::store::add_to_linker(linker, bound)?;

        let mut session = linker.instance(SESSION)?;
        let (state, link) = (self.state.clone(), self.link.clone());
        session.func_new("resume", move |mut store, _, _, results| {
            store.data_mut().table.push(Life {
                state: state.clone(),
                link: link.clone(),
            })?;
            let mut link = link.lock();
            let restarted = std::mem::replace(&mut link.started, true);
            results[0] = Val::Option(
                link.mounted
                    .as_ref()
                    .filter(|_| restarted)
                    .map(|intent| Box::new(mounting(intent))),
            );
            if restarted {
                log::warn!("app: restarted, mounting it where it was");
            }
            Ok(())
        })?;
        let (calls, link) = (self.calls.clone(), self.link.clone());
        session.func_new_concurrent("next", move |_: &Accessor<SharedCtx>, _, _, results| {
            let (calls, link) = (calls.clone(), link.clone());
            Box::pin(async move {
                let Some((call, reply)) = calls.lock().await.recv().await else {
                    wasmtime::bail!("the shell closed the app");
                };
                let mut link = link.lock();
                if let Call::Mount(intent) | Call::SetIntent(intent) = &call {
                    link.mounted = Some(intent.clone());
                }
                link.in_flight = Some(reply);
                if let Call::Trap = call {
                    wasmtime::bail!("the app trapped, as the shell asked");
                }
                results[0] = call.to_val();
                Ok(())
            })
        })?;
        let link = self.link.clone();
        session.func_wrap(
            "done",
            move |_: wasmtime::StoreContextMut<'_, SharedCtx>,
                  (outcome,): (Result<String, String>,)| {
                // None: the remount after a restart, which no one waits for.
                if let Some(reply) = link.lock().in_flight.take() {
                    let _ = reply.send(Outcome::Done(outcome));
                }
                Ok(())
            },
        )?;
        Ok(())
    }
}

/// The app, as the shell's loop calls it (`lib.rs`'s `drive`): each call
/// goes to the adapter, and ends with what the app drew since the last.
pub(crate) struct Service {
    state: Arc<Mutex<State>>,
    calls: mpsc::UnboundedSender<Pending>,
    gone: watch::Receiver<Option<String>>,
}

impl Service {
    async fn call(&self, call: Call) -> Result<Result<String, String>> {
        let what = format!("{call:?}");
        let (reply, outcome) = oneshot::channel();
        self.calls
            .send((call, reply))
            .map_err(|_| anyhow!("the app's gone"))?;
        let mut gone = self.gone.clone();
        tokio::select! {
            outcome = outcome => match outcome.context("the app's gone")? {
                Outcome::Done(result) => Ok(result),
                Outcome::Restarted => {
                    log::warn!("app: it trapped in {what}");
                    Ok(Ok(String::new()))
                }
            },
            why = gone.wait_for(Option::is_some) => {
                let why = why.ok().and_then(|w| w.clone()).unwrap_or_default();
                bail!("{why} (in {what}), after {MAX_RESTARTS} restarts")
            }
        }
    }

    async fn turn(&self, call: Call) -> Result<Turn> {
        let what = format!("{call:?}");
        let result = self.call(call).await;
        let turn = self.take_turn();
        result?.map_err(|e| anyhow!("{what}: {e}"))?;
        Ok(turn)
    }
}

impl Service {
    pub(crate) async fn mount(&self, intent: &Intent) -> Result<Turn> {
        self.turn(Call::Mount(intent.clone())).await
    }

    pub(crate) async fn dispatch(&self, handler: u32, event: &Event) -> Result<Turn> {
        self.turn(Call::Dispatch(handler, event.clone())).await
    }

    pub(crate) async fn set_intent(&self, intent: &Intent) -> Result<Turn> {
        self.turn(Call::SetIntent(intent.clone())).await
    }

    pub(crate) async fn title(&self) -> Result<String> {
        self.call(Call::Title)
            .await?
            .map_err(|e| anyhow!("get-title: {e}"))
    }

    pub(crate) async fn unmount(&self) -> Result<Turn> {
        self.turn(Call::Unmount).await
    }

    pub(crate) async fn trap(&self) -> Result<Turn> {
        self.turn(Call::Trap).await
    }

    /// The ops and intents since the last turn.
    pub(crate) fn take_turn(&self) -> Turn {
        let mut state = self.state.lock();
        Turn {
            ops: state.dom.take(),
            started: state
                .started
                .drain(..)
                .map(|i| Intent::from_bindings(&i))
                .collect(),
        }
    }
}

/// [`crate::start`]'s app thread.
pub(crate) async fn run(
    engine: wash_runtime::engine::Engine,
    name: &str,
    bytes: &[u8],
    intent: Intent,
    store: Option<StoreLink>,
    network: crate::egress::Policy,
    inbox: &mut mpsc::UnboundedReceiver<Command>,
    updates: &async_channel::Sender<Update>,
) -> Result<()> {
    let started = std::time::Instant::now();
    let composed = compose(bytes.to_vec(), adapter()?)?;
    let uses_store = composed
        .imports
        .iter()
        .any(|name| name.starts_with("meshx:query/store@"));
    let endpoint = crate::find_store(name, store, uses_store, updates).await;

    let settings = crate::settings::Settings::shared().scope(format!("app:{name}"));
    let state = Arc::new(Mutex::new(State::new(endpoint, settings)));
    let woke = state.lock().dom.waker();
    let (calls, pending) = mpsc::unbounded_channel();
    let (gone, gone_rx) = watch::channel(None);
    let shell = Arc::new(Shell {
        state: state.clone(),
        link: Arc::new(Mutex::new(Link {
            in_flight: None,
            mounted: None,
            started: false,
            lives: MAX_RESTARTS + 1,
            gone,
        })),
        calls: Arc::new(tokio::sync::Mutex::new(pending)),
    });
    // What it may reach over `wasi:http`: the endpoints it was granted.
    let policy = Arc::new(network);
    let allowed_hosts: Arc<[_]> = policy.allowed_hosts().into();
    let host = HostBuilder::new()
        .with_engine(engine)
        .with_http_handler(Arc::new(crate::egress::Egress::new(policy)))
        .with_plugin(shell)?
        .build()?
        .start()
        .await?;
    if !composed.types_only.is_empty() {
        log::debug!(
            "app {name}: imports of types alone, nothing to provide: {}",
            composed.types_only.iter().cloned().collect::<Vec<_>>().join(", ")
        );
    }
    // What it imports that isn't WASI's: what the host binds it to.
    let host_interfaces = composed
        .imports
        .iter()
        .filter(|name| !name.starts_with("wasi:"))
        .map(|name| WitInterface::from(name.as_str()))
        .collect();
    let workload_id = format!("app-{name}");
    host.workload_start(types::WorkloadStartRequest {
        workload_id: workload_id.clone(),
        workload: types::Workload {
            namespace: "meshx".into(),
            name: name.into(),
            annotations: Default::default(),
            service: Some(types::Service {
                bytes: composed.bytes.into(),
                digest: None,
                // The granted endpoints' origins; none: every request is
                // refused.
                local_resources: types::LocalResources {
                    environment: [("MESHX_APP".to_string(), name.to_string())].into(),
                    allowed_hosts,
                    ..Default::default()
                },
                max_restarts: MAX_RESTARTS,
            }),
            components: vec![],
            host_interfaces,
            volumes: vec![],
            owner: None,
        },
    })
    .await
    .context("starting the app's workload")?;
    log::info!(
        "app {name}: a wash service, started in {:.0?}",
        started.elapsed()
    );

    let app = Service {
        state,
        calls,
        gone: gone_rx,
    };
    let result = crate::drive(&app, &woke, name, intent, started, inbox, updates).await;
    let _ = host
        .workload_stop(types::WorkloadStopRequest { workload_id })
        .await;
    result
}

#[cfg(test)]
mod types_only_tests {
    use wac_graph::CompositionGraph;
    use wac_graph::types::Package;

    /// An import of types alone needs nothing provided; one with a
    /// function or a resource does.
    #[test]
    fn only_an_import_of_types_alone_needs_nothing() {
        let app = wat::parse_str(
            r#"(component
                (import "meshx:formula/types@0.1.0" (instance
                    (type (enum "num" "name"))
                    (export "error" (type (eq 0)))))
                (import "meshx:formula/engine@0.1.0" (instance
                    (export "eval" (func))))
                (import "meshx:xlsx/book@0.1.0" (instance
                    (export "book" (type (sub resource))))))"#,
        )
        .unwrap();
        let mut graph = CompositionGraph::new();
        let app = Package::from_bytes("t:app", None, app, graph.types_mut()).unwrap();
        let world = &graph.types()[app.ty()];
        let only: Vec<_> = world
            .imports
            .iter()
            .filter(|(_, item)| super::types_only(graph.types(), item))
            .map(|(name, _)| name.as_str())
            .collect();
        assert_eq!(only, ["meshx:formula/types@0.1.0"]);
    }
}
