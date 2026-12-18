//! Spike: an app as a wash *service* (spikes/wash-service/README.md).
//!
//! An app is a reactor (no `run`), as a yel app is, so it can be composed into
//! another app too. To open it, the shell composes it with the run adapter
//! (spikes/wash-service/adapter), in memory, and starts the result as a
//! workload's long-lived service on a wash host. The adapter's `run` makes the
//! calls the shell asks for (`session.next`), one at a time, and ends each
//! with `session.done`, where the shell takes the turn: what the app drew
//! since the last one. If the app traps, wash starts the service again and
//! the adapter mounts it where it was (`session.resume`).
//!
//! ```text
//! (cd spikes/wash-service/guest && cargo +stable build --release --target wasm32-wasip2)
//! (cd spikes/wash-service/adapter && cargo +stable build --release --target wasm32-wasip2)
//! cargo run -p meshx-runtime --example wash_service -- \
//!   out/cargo/wasm32-wasip2/release/spike_guest.wasm out/cargo/wasm32-wasip2/release/spike_adapter.wasm
//! ```

use std::collections::HashSet;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Context as _, Result, bail};
use tokio::sync::mpsc;
use wac_graph::types::Package;
use wac_graph::{CompositionGraph, EncodeOptions};
use wash_runtime::engine::ctx::SharedCtx;
use wash_runtime::engine::workload::WorkloadItem;
use wash_runtime::host::{HostApi, HostBuilder};
use wash_runtime::plugin::{HostPlugin, WitInterfaces};
use wash_runtime::types;
use wash_runtime::wit::{WitInterface, WitWorld};
use wasmtime::component::{Accessor, ComponentType, Lift, Lower};

const ID: &str = "meshx-shell";
const DOM: &str = "meshx:spike/dom@0.1.0";
const SESSION: &str = "meshx:shell-spike/session@0.1.0";
/// The adapter's import the app's `app-component` is wired to.
const APP: &str = "meshx:shell-spike/app-component@0.1.0";
const RUN: &str = "wasi:cli/run@0.3.0";

/// The adapter and the app, as one component whose only export is `run`.
/// The app's `app-component` is found by name, under whichever package the
/// app exports it, and wired to the adapter by type. Whatever either
/// imports, the result imports.
fn compose(app: Vec<u8>, adapter: Vec<u8>) -> Result<Vec<u8>> {
    let mut graph = CompositionGraph::new();
    let app = Package::from_bytes("meshx:app", None, app, graph.types_mut())?;
    let export = graph.types()[app.ty()]
        .exports
        .keys()
        .find(|name| {
            name.split('@')
                .next()
                .is_some_and(|n| n.ends_with("/app-component"))
        })
        .context("the app exports no app-component")?
        .clone();
    let app = graph.register_package(app)?;
    let adapter = Package::from_bytes("meshx:run-adapter", None, adapter, graph.types_mut())?;
    let adapter = graph.register_package(adapter)?;

    let app = graph.instantiate(app);
    let adapter = graph.instantiate(adapter);
    let component = graph.alias_instance_export(app, &export)?;
    graph.set_instantiation_argument(adapter, APP, component)?;
    let run = graph.alias_instance_export(adapter, RUN)?;
    graph.export(run, RUN)?;
    log::info!("composed: {export} -> {APP}");
    Ok(graph.encode(EncodeOptions::default())?)
}

/// `session.command`.
#[derive(ComponentType, Lift, Lower, Clone, Debug)]
#[component(variant)]
enum Command {
    #[component(name = "mount")]
    Mount(String),
    #[component(name = "dispatch")]
    Dispatch(u32),
    #[component(name = "title")]
    Title,
}

/// A call's end: how it went, and what the app drew since the last one.
#[derive(Debug)]
struct Turn {
    outcome: Result<String, String>,
    ops: Vec<String>,
}

/// What the shell keeps of an app, outside the app's instance, so a restart
/// doesn't lose it.
#[derive(Default)]
struct Kept {
    ops: Vec<String>,
    /// Where it was last mounted.
    location: Option<String>,
    /// The call it's making, if any.
    in_flight: Option<Command>,
    /// Whether `run` has started before: a second start is a restart.
    started: bool,
}

/// The shell, as a wash host plugin: it serves the app's `dom` and the
/// adapter's `session`.
struct Shell {
    kept: Arc<Mutex<Kept>>,
    commands: Arc<tokio::sync::Mutex<mpsc::Receiver<Command>>>,
    turns: mpsc::UnboundedSender<Turn>,
}

impl Shell {
    fn turn(
        kept: &Mutex<Kept>,
        turns: &mpsc::UnboundedSender<Turn>,
        outcome: Result<String, String>,
    ) {
        let mut kept = kept.lock().unwrap();
        kept.in_flight = None;
        let ops = std::mem::take(&mut kept.ops);
        let _ = turns.send(Turn { outcome, ops });
    }
}

#[async_trait::async_trait]
impl HostPlugin for Shell {
    fn id(&self) -> &'static str {
        ID
    }

    fn world(&self) -> WitWorld {
        WitWorld {
            imports: HashSet::from([WitInterface::from(DOM), WitInterface::from(SESSION)]),
            exports: HashSet::new(),
        }
    }

    async fn on_workload_item_bind<'a>(
        &self,
        item: &mut WorkloadItem<'a>,
        _interfaces: WitInterfaces<'_>,
    ) -> Result<()> {
        log::info!("bind {} (service: {})", item.id(), item.is_service());
        let linker = item.linker()?;

        let kept = self.kept.clone();
        linker.instance(DOM)?.func_wrap(
            "push",
            move |_: wasmtime::StoreContextMut<'_, SharedCtx>, (op,): (String,)| {
                kept.lock().unwrap().ops.push(op);
                Ok(())
            },
        )?;

        let mut session = linker.instance(SESSION)?;
        let (kept, turns) = (self.kept.clone(), self.turns.clone());
        session.func_wrap(
            "resume",
            move |_: wasmtime::StoreContextMut<'_, SharedCtx>, (): ()| {
                let mut state = kept.lock().unwrap();
                if !std::mem::replace(&mut state.started, true) {
                    return Ok((None::<String>,));
                }
                // A restart: the call the app trapped in ends here, and the
                // drawing starts over.
                let trapped = state.in_flight.take();
                state.ops.clear();
                let location = state.location.clone();
                drop(state);
                if let Some(call) = trapped {
                    let _ = turns.send(Turn {
                        outcome: Err(format!("the app stopped in {call:?}; restarted")),
                        ops: vec![],
                    });
                }
                Ok((location,))
            },
        )?;
        let (kept, commands) = (self.kept.clone(), self.commands.clone());
        session.func_wrap_concurrent("next", move |_: &Accessor<SharedCtx>, (): ()| {
            let (kept, commands) = (kept.clone(), commands.clone());
            Box::pin(async move {
                let Some(command) = commands.lock().await.recv().await else {
                    wasmtime::bail!("the shell closed the app");
                };
                let mut kept = kept.lock().unwrap();
                if let Command::Mount(uri) = &command {
                    kept.location = Some(uri.clone());
                }
                kept.in_flight = Some(command.clone());
                Ok((command,))
            })
        })?;
        let (kept, turns) = (self.kept.clone(), self.turns.clone());
        session.func_wrap(
            "done",
            move |_: wasmtime::StoreContextMut<'_, SharedCtx>,
                  (outcome,): (Result<String, String>,)| {
                Shell::turn(&kept, &turns, outcome);
                Ok(())
            },
        )?;
        Ok(())
    }
}

#[tokio::main]
async fn main() -> Result<()> {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info")).init();
    let mut args = std::env::args().skip(1);
    let (Some(app), Some(adapter)) = (args.next(), args.next()) else {
        bail!("usage: wash_service <app.wasm> <adapter.wasm>");
    };
    let composed = compose(std::fs::read(app)?, std::fs::read(adapter)?)?;

    let (send, commands) = mpsc::channel(16);
    let (turns, mut turn) = mpsc::unbounded_channel();
    let shell = Arc::new(Shell {
        kept: Default::default(),
        commands: Arc::new(tokio::sync::Mutex::new(commands)),
        turns,
    });
    let host = HostBuilder::new()
        .with_engine(runtime::engine()?)
        .with_plugin(shell.clone())?
        .build()?
        .start()
        .await?;
    let started = host
        .workload_start(types::WorkloadStartRequest {
            workload_id: "axiom".into(),
            workload: types::Workload {
                namespace: "meshx".into(),
                name: "axiom".into(),
                annotations: Default::default(),
                service: Some(types::Service {
                    bytes: composed.into(),
                    digest: None,
                    // No `allowed_hosts`: every outgoing request refused.
                    local_resources: Default::default(),
                    max_restarts: 1,
                }),
                components: vec![],
                host_interfaces: vec![WitInterface::from(DOM), WitInterface::from(SESSION)],
                volumes: vec![],
                owner: None,
            },
        })
        .await?;
    println!("started: {:?}", started.workload_status.workload_state);

    let mut next_turn = async || {
        tokio::time::timeout(Duration::from_secs(10), turn.recv())
            .await
            .context("no turn in 10s")?
            .context("the app is gone")
    };
    let script = [
        Command::Mount("meshx://axiom/items".into()),
        Command::Dispatch(1),
        Command::Dispatch(7),
        Command::Title,
        Command::Dispatch(99),
        Command::Dispatch(1),
        Command::Title,
    ];
    for command in script {
        println!("> {command:?}");
        send.send(command.clone()).await?;
        let mut turn = next_turn().await?;
        println!("  {:?} {:?}", turn.outcome, turn.ops);
        if turn.outcome.is_err() {
            // The restart's own turn: the app mounted where it was.
            turn = next_turn().await?;
            println!("  (restarted) {:?} {:?}", turn.outcome, turn.ops);
        }
    }
    Ok(())
}
