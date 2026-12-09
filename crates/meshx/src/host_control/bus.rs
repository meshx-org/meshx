//! The shared command bus, after Cloud Hypervisor's: every front end (its
//! REST socket, D-Bus, the CLI) sends an `ApiRequest` with a reply channel
//! into one mpsc channel, and a single VMM control loop that owns the VMM
//! answers them.
//!
//! Here every transport (vsock, a Unix socket or named pipe, a listener's many
//! connections, an in-process caller) holds a [`CommandBus`] and nothing
//! else. Only the control core, draining the [`CommandReceiver`], touches the
//! host. Transports can therefore run as their own tasks, and adding one
//! never changes how a command is carried out.

use anyhow::Context as _;
use tokio::sync::{mpsc, oneshot};

use super::envelope::{ControlRequest, ControlResponse};

/// One request and where its answer goes.
pub struct Command {
    pub request: ControlRequest,
    pub reply: oneshot::Sender<ControlResponse>,
}

/// The sending side: clone one per transport or connection.
#[derive(Clone)]
pub struct CommandBus {
    sender: mpsc::Sender<Command>,
}

/// The receiving side, drained by the control core.
pub type CommandReceiver = mpsc::Receiver<Command>;

/// A bus holding at most `capacity` commands not yet taken by the core.
/// Senders wait when it is full, so a flood of requests is backpressure on
/// the transports, not memory.
pub fn channel(capacity: usize) -> (CommandBus, CommandReceiver) {
    let (sender, receiver) = mpsc::channel(capacity);
    (CommandBus { sender }, receiver)
}

impl CommandBus {
    /// Send `request` and wait for its answer.
    pub async fn call(&self, request: ControlRequest) -> anyhow::Result<ControlResponse> {
        let (reply, answer) = oneshot::channel();
        self.sender
            .send(Command { request, reply })
            .await
            .ok()
            .context("the host is shutting down")?;
        answer.await.context("the host stopped before answering")
    }
}
