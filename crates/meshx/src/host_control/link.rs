//! Requests the host makes of its controller, over the connections the
//! controller's own commands arrive on.
//!
//! Every connection a transport serves attaches its outgoing queue here for
//! as long as it lasts. A host request goes to the controller that connected
//! most recently, and waits for the answer that echoes its id. When that
//! connection closes, its unanswered requests fail at once rather than
//! waiting out their timeout.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use tokio::sync::{mpsc, oneshot};

use super::envelope::{ControlResponse, IssueRequest, IssueResponse, control_response};

/// Why a host request got no answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LinkError {
    /// No controller is connected.
    NotConnected,
    /// The connection closed before the controller answered.
    Disconnected,
    /// The controller did not answer in time.
    TimedOut(Duration),
}

impl std::fmt::Display for LinkError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotConnected => f.write_str("no controller is connected"),
            Self::Disconnected => f.write_str("the controller disconnected before answering"),
            Self::TimedOut(after) => write!(f, "the controller did not answer within {after:?}"),
        }
    }
}

impl std::error::Error for LinkError {}

/// The host's side of every controller connection. Cloning shares it.
#[derive(Clone, Default)]
pub struct ControllerLink {
    inner: Arc<Inner>,
}

#[derive(Default)]
struct Inner {
    state: Mutex<State>,
    next_connection: AtomicU64,
    next_request: AtomicU64,
}

#[derive(Default)]
struct State {
    /// Attached connections, oldest first.
    connections: Vec<(u64, mpsc::UnboundedSender<ControlResponse>)>,
    /// Unanswered requests by id, with the connection each went out on.
    pending: HashMap<String, (u64, oneshot::Sender<IssueResponse>)>,
}

/// A connection's place on the link; dropping it detaches the connection
/// and fails the requests still waiting on it.
pub struct Attachment {
    link: ControllerLink,
    connection: u64,
}

impl Drop for Attachment {
    fn drop(&mut self) {
        let mut state = self.link.state();
        state.connections.retain(|(id, _)| *id != self.connection);
        state.pending.retain(|_, (on, _)| *on != self.connection);
    }
}

impl ControllerLink {
    pub fn new() -> Self {
        Self::default()
    }

    /// Route host requests to `outbox` until the returned attachment drops.
    pub fn attach(&self, outbox: mpsc::UnboundedSender<ControlResponse>) -> Attachment {
        let connection = self.inner.next_connection.fetch_add(1, Ordering::Relaxed);
        self.state().connections.push((connection, outbox));
        Attachment {
            link: self.clone(),
            connection,
        }
    }

    /// Hand the controller's answer to the request waiting for it. False
    /// when no request with that id is waiting (it timed out, or the id is
    /// not one of ours).
    pub fn answer(&self, id: &str, response: IssueResponse) -> bool {
        match self.state().pending.remove(id) {
            Some((_, waiting)) => waiting.send(response).is_ok(),
            None => false,
        }
    }

    /// Ask the most recently connected controller to issue a credential.
    pub async fn issue(
        &self,
        request: IssueRequest,
        timeout: Duration,
    ) -> Result<IssueResponse, LinkError> {
        let id = format!(
            "host-{}",
            self.inner.next_request.fetch_add(1, Ordering::Relaxed)
        );
        let (answer, answered) = oneshot::channel();
        {
            let mut state = self.state();
            let Some((connection, outbox)) = state.connections.last() else {
                return Err(LinkError::NotConnected);
            };
            let connection = *connection;
            let sent = outbox.send(ControlResponse {
                id: id.clone(),
                body: Some(control_response::Body::Issue(request)),
                error: String::new(),
            });
            if sent.is_err() {
                return Err(LinkError::Disconnected);
            }
            state.pending.insert(id.clone(), (connection, answer));
        }
        match tokio::time::timeout(timeout, answered).await {
            Ok(Ok(response)) => Ok(response),
            Ok(Err(_)) => Err(LinkError::Disconnected),
            Err(_) => {
                self.state().pending.remove(&id);
                Err(LinkError::TimedOut(timeout))
            }
        }
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.inner
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host_control::envelope::issue_response;

    const LONG: Duration = Duration::from_secs(10);

    fn request() -> IssueRequest {
        IssueRequest {
            workload_id: "w-1".into(),
            ..Default::default()
        }
    }

    fn refused(why: &str) -> IssueResponse {
        IssueResponse {
            result: Some(issue_response::Result::Refused(why.into())),
        }
    }

    #[tokio::test]
    async fn without_a_controller_a_request_fails_at_once() {
        let link = ControllerLink::new();
        assert_eq!(
            link.issue(request(), LONG).await,
            Err(LinkError::NotConnected)
        );
    }

    #[tokio::test]
    async fn the_answer_with_the_same_id_completes_the_request() {
        let link = ControllerLink::new();
        let (outbox, mut sent) = mpsc::unbounded_channel();
        let _attached = link.attach(outbox);
        let asking = tokio::spawn({
            let link = link.clone();
            async move { link.issue(request(), LONG).await }
        });
        let message = sent.recv().await.unwrap();
        assert!(matches!(
            message.body,
            Some(control_response::Body::Issue(ref r)) if r.workload_id == "w-1"
        ));
        assert!(!link.answer("someone-else", refused("no")));
        assert!(link.answer(&message.id, refused("no")));
        assert_eq!(asking.await.unwrap(), Ok(refused("no")));
        // Answered once; a duplicate answer finds nothing waiting.
        assert!(!link.answer(&message.id, refused("again")));
    }

    #[tokio::test]
    async fn requests_go_to_the_newest_connection() {
        let link = ControllerLink::new();
        let (old, mut old_sent) = mpsc::unbounded_channel();
        let (new, mut new_sent) = mpsc::unbounded_channel();
        let _old = link.attach(old);
        let newest = link.attach(new);
        let _ = tokio::time::timeout(Duration::from_millis(10), link.issue(request(), LONG)).await;
        assert!(new_sent.try_recv().is_ok());
        assert!(old_sent.try_recv().is_err());

        // Once it goes away, the older one is used again.
        drop(newest);
        let _ = tokio::time::timeout(Duration::from_millis(10), link.issue(request(), LONG)).await;
        assert!(old_sent.try_recv().is_ok());
    }

    #[tokio::test]
    async fn a_closing_connection_fails_its_waiting_requests() {
        let link = ControllerLink::new();
        let (outbox, mut sent) = mpsc::unbounded_channel();
        let attached = link.attach(outbox);
        let asking = tokio::spawn({
            let link = link.clone();
            async move { link.issue(request(), LONG).await }
        });
        sent.recv().await.unwrap();
        drop(attached);
        assert_eq!(asking.await.unwrap(), Err(LinkError::Disconnected));
    }

    #[tokio::test]
    async fn an_unanswered_request_times_out_and_is_forgotten() {
        let link = ControllerLink::new();
        let (outbox, mut sent) = mpsc::unbounded_channel();
        let _attached = link.attach(outbox);
        let short = Duration::from_millis(20);
        assert_eq!(
            link.issue(request(), short).await,
            Err(LinkError::TimedOut(short))
        );
        let late = sent.recv().await.unwrap();
        assert!(!link.answer(&late.id, refused("late")));
    }
}
