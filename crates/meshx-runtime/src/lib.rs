//! MeshX's app runtime.
//!
//! - A yel app (a UI component exporting `app-component`) runs as a wash
//!   *service*, a workload's one long-lived instance, on a wash host of its
//!   own, for as long as its window is open ([`start`], [`service`]). It's
//!   composed with the run adapter, whose `run` makes the shell's calls on
//!   it, and its imports are served by the shell's wash plugin.
//! - It hands the shell its DOM as op batches ([`dom`]): one per turn, as the
//!   C++ shell does.
//! - Its wasmtime is wash-runtime's ([`engine`]), the host the meshx CLI and
//!   the server run their workloads on, so wash's linker, egress and
//!   restarts serve it as they serve the server's workloads (docs/shell.md).

pub mod egress;
pub mod app;
pub mod content;
pub mod dom;
pub mod fiber;
pub mod grants;
mod host;
mod providers;
pub mod service;
pub mod settings;
mod store;

use anyhow::Result;

pub use app::{Event, Intent};
pub use store::{Reply, Store};

/// The canonical `meshx:query` types an app's store calls carry: the store's
/// own (`meshx_query_store::bindings`).
pub mod query {
    pub use crate::store::{schema, store};
}
pub use wash_runtime;
pub use wasmtime;

/// The engine apps run on: wash-runtime's, with the component model's async
/// ABI on (a yel app's `mount` and `dispatch` are `async func`s).
pub fn engine() -> Result<wash_runtime::engine::Engine> {
    wash_runtime::engine::Engine::builder()
        .with_wasm_proposal(wash_runtime::engine::WasmProposal::ComponentModelAsync)
        .build()
}

/// How an app finds the store, asked only by an app that imports
/// `meshx:query`: it starts the store, and answers with it or why there's
/// none.
pub type StoreLink =
    Box<dyn FnOnce() -> async_channel::Receiver<Result<std::sync::Arc<dyn Store>, String>> + Send>;

/// What an app sends the shell.
#[derive(Debug)]
pub enum Update {
    /// What it's waiting for before it can mount.
    Waiting(String),
    /// A turn: its ops, and the title as it stands after it.
    Turn { ops: Vec<dom::Op>, title: String },
    /// The app stopped: it failed to start, or trapped.
    Stopped(String),
}

enum Command {
    Dispatch(u32, Event),
    SetIntent(Intent),
    Trap,
}

/// The shell's hold on a running app. Dropping it ends the app.
#[derive(Clone)]
pub struct AppHandle {
    commands: tokio::sync::mpsc::UnboundedSender<Command>,
    /// The app, as what's granted to it is (`app:<name>`).
    app: String,
}

impl AppHandle {
    /// Grants the app `source` (a file or bytes dropped on it from outside), as
    /// `access` allows: the token it reaches it by through `meshx:data/handles`.
    pub fn grant(&self, source: grants::Source, access: content::Access) -> String {
        grants::shared().grant(&self.app, source, access)
    }

    /// Calls handler `handler` with `event`.
    pub fn dispatch(&self, handler: u32, event: Event) {
        let _ = self.commands.send(Command::Dispatch(handler, event));
    }

    /// Takes the app to `intent` (a nav row's `to`).
    pub fn set_intent(&self, intent: Intent) {
        let _ = self.commands.send(Command::SetIntent(intent));
    }

    /// For tests: the app traps in its next call, as one with a fault
    /// would, and wash starts it again.
    #[doc(hidden)]
    pub fn trap(&self) {
        let _ = self.commands.send(Command::Trap);
    }
}

/// Starts the app in `bytes` on a thread of its own, mounted for `intent`:
/// composed with the run adapter, as a wash service on a host of its own,
/// its imports served by the shell's plugin ([`service`]). If it imports
/// `meshx:query`, `store` is asked where the store is (none: it has none).
/// Its updates come on the receiver, a turn at a time. If it traps, wash
/// starts it again and it's mounted where it was.
pub fn start(
    engine: wash_runtime::engine::Engine,
    name: String,
    bytes: Vec<u8>,
    intent: Intent,
    store: Option<StoreLink>,
    network: egress::Policy,
) -> (AppHandle, async_channel::Receiver<Update>) {
    spawn(name, move |name, mut inbox, updates| async move {
        service::run(engine, &name, &bytes, intent, store, network, &mut inbox, &updates).await
    })
}

/// Runs `body` on a thread of the app's own; an error it ends with is the
/// app's `Stopped`.
fn spawn<F, Fut>(name: String, body: F) -> (AppHandle, async_channel::Receiver<Update>)
where
    F: FnOnce(
            String,
            tokio::sync::mpsc::UnboundedReceiver<Command>,
            async_channel::Sender<Update>,
        ) -> Fut
        + Send
        + 'static,
    Fut: std::future::Future<Output = Result<()>>,
{
    let (commands, inbox) = tokio::sync::mpsc::unbounded_channel();
    let (updates, outbox) = async_channel::unbounded();
    let thread = format!("app {name}");
    let app = format!("app:{name}");
    std::thread::Builder::new()
        .name(thread)
        .spawn(move || {
            let runtime = match tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            {
                Ok(runtime) => runtime,
                Err(e) => {
                    let _ = updates.send_blocking(Update::Stopped(e.to_string()));
                    return;
                }
            };
            runtime.block_on(async move {
                let stopped = updates.clone();
                if let Err(e) = body(name.clone(), inbox, updates).await {
                    log::error!("app {name}: {e:#}");
                    let _ = stopped.send(Update::Stopped(format!("{e:#}"))).await;
                }
            });
        })
        .expect("spawning an app's thread");
    (AppHandle { commands, app }, outbox)
}

/// The store, for an app that imports `meshx:query` (`uses`): asked of
/// `link`, the shell told while it starts.
async fn find_store(
    name: &str,
    link: Option<StoreLink>,
    uses: bool,
    updates: &async_channel::Sender<Update>,
) -> Option<std::sync::Arc<dyn Store>> {
    let link = link.filter(|_| uses)?;
    let _ = updates
        .send(Update::Waiting("Starting the local services…".into()))
        .await;
    match link().recv().await {
        Ok(Ok(store)) => Some(store),
        Ok(Err(why)) => {
            log::warn!("app {name}: no store: {why}");
            None
        }
        Err(_) => None,
    }
}

/// The app's life once it's running: mounted for `intent`, then a turn for
/// each of the shell's commands and each change of its own, until the
/// window goes.
async fn drive(
    app: &service::Service,
    woke: &tokio::sync::Notify,
    name: &str,
    intent: Intent,
    started: std::time::Instant,
    inbox: &mut tokio::sync::mpsc::UnboundedReceiver<Command>,
    updates: &async_channel::Sender<Update>,
) -> Result<()> {
    let mut turn = app.mount(&intent).await?;
    log::info!(
        "app {name}: mounted in {:.0?}, {} ops",
        started.elapsed(),
        turn.ops.len()
    );
    loop {
        // An intent for a place of the app's own takes it there (its
        // nav); what goes elsewhere has nowhere to go yet.
        let mut ops = std::mem::take(&mut turn.ops);
        for next in std::mem::take(&mut turn.started) {
            if same_app(&intent, &next) {
                let mut more = app.set_intent(&next).await?;
                ops.append(&mut more.ops);
                turn.started.append(&mut more.started);
            } else {
                log::info!(
                    "app {name}: started {} {:?}: nothing answers yet",
                    next.action,
                    next.uri
                );
            }
        }
        if !ops.is_empty() {
            let title = app.title().await?;
            if updates.send(Update::Turn { ops, title }).await.is_err() {
                break; // the window's gone
            }
        }
        // The app's store runs while this waits: a task of the app's
        // that changes its tree (a load it started at mount) wakes it,
        // and what it did is a turn of its own.
        turn = tokio::select! {
            command = inbox.recv() => match command {
                None => break,
                Some(Command::Dispatch(handler, event)) => app.dispatch(handler, &event).await?,
                Some(Command::SetIntent(next)) => app.set_intent(&next).await?,
                Some(Command::Trap) => app.trap().await?,
            },
            () = woke.notified() => app.take_turn(),
        };
    }
    let _ = app.unmount().await;
    Ok(())
}

/// Whether `next` is a place of the app that was started for `first`: the
/// same scheme and authority.
fn same_app(first: &Intent, next: &Intent) -> bool {
    fn authority(uri: &str) -> Option<&str> {
        let (scheme, rest) = uri.split_once("://")?;
        // The authority ends at a path, a query or a fragment: a place of
        // the app's own may be any of them (`meshx://projects?d=group:x`).
        let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
        Some(&uri[..scheme.len() + 3 + end])
    }
    let first = first.uri.as_deref().and_then(authority);
    let next = next.uri.as_deref().and_then(authority);
    first.is_some() && first == next
}

#[cfg(test)]
mod same_app_tests {
    use super::{Intent, same_app};

    #[test]
    fn a_query_or_fragment_stays_in_the_app() {
        let first = Intent::view("meshx://projects-next");
        assert!(same_app(&first, &Intent::view("meshx://projects-next?d=group:priority")));
        assert!(same_app(&first, &Intent::view("meshx://projects-next/issues/1#top")));
        assert!(!same_app(&first, &Intent::view("meshx://projects?d=x")));
    }
}
