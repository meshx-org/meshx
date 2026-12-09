//! Windows named pipes.
//!
//! A pipe has no file to protect with a mode, so access comes from the pipe's
//! default security: only its creator, SYSTEM and Administrators may write to
//! it, which is what sending a command takes. Remote clients are refused.

use anyhow::anyhow;
use tokio::net::windows::named_pipe::{ClientOptions, NamedPipeServer, ServerOptions};
use tokio::sync::Mutex;

use super::ControlStream;

pub(super) fn dial(name: &str) -> std::io::Result<ControlStream> {
    Ok(Box::new(ClientOptions::new().open(name)?))
}

/// A served `listen-pipe:` pipe. Each controller gets its own instance of the
/// pipe; the next one is created as soon as the last is taken.
pub(super) struct Listener {
    name: String,
    next: Mutex<NamedPipeServer>,
}

impl Listener {
    /// Create the first instance of `name`, which fails if another process
    /// already serves it.
    pub(super) fn bind(name: &str) -> anyhow::Result<Self> {
        let first = ServerOptions::new()
            .first_pipe_instance(true)
            .reject_remote_clients(true)
            .create(name)
            .map_err(|e| match e.kind() {
                std::io::ErrorKind::PermissionDenied => {
                    anyhow!("{name} is already served by another host")
                }
                _ => anyhow::Error::new(e).context(format!("failed to listen on {name}")),
            })?;
        Ok(Self {
            name: name.to_string(),
            next: Mutex::new(first),
        })
    }

    pub(super) async fn accept(&self) -> std::io::Result<ControlStream> {
        let mut next = self.next.lock().await;
        let connected = next.connect().await;
        // Whether or not a controller came, this instance is spent.
        let fresh = ServerOptions::new()
            .reject_remote_clients(true)
            .create(&self.name)?;
        let taken = std::mem::replace(&mut *next, fresh);
        connected?;
        Ok(Box::new(taken))
    }
}
