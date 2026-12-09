//! Where `meshx host` takes its commands from, the way Cloud Hypervisor takes
//! the same API over more than one socket:
//!
//! - `vsock:<port>`: inside a VM, dial the hypervisor host (CID 2), where the
//!   controller listens. With `MESHX_VSOCK_PATH` set, dial the
//!   `{prefix}_{port}` Unix socket instead: Cloud Hypervisor's hybrid-vsock
//!   naming, for running the same host outside a VM.
//! - `unix:<path>`: dial a Unix socket a controller listens on.
//! - `listen:<path>`: listen on a Unix socket (mode 0600) and serve every
//!   controller that connects, for running a host locally.
//!
//! Whichever it is, a transport only frames requests onto the
//! [command bus](super::bus) and answers back; it never touches the host.

use std::fmt;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::pin;
use std::str::FromStr;
use std::time::Duration;

use anyhow::{Context as _, bail};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::{UnixListener, UnixStream};
use tokio::task::JoinSet;
use tracing::{debug, info, warn};

use super::bus::CommandBus;
use super::envelope::{ControlRequest, ControlResponse, control_request};
use super::framing::{MsgReader, MsgWriter};
use super::link::ControllerLink;

/// When set, `vsock:<port>` dials the `{prefix}_{port}` Unix socket
/// in place of AF_VSOCK.
pub const VSOCK_PATH_ENV: &str = "MESHX_VSOCK_PATH";

/// The vsock CID of the hypervisor host, as seen from a guest.
#[cfg(target_os = "linux")]
const VSOCK_HOST_CID: u32 = 2;

/// How often, and how far apart, a dialing host retries before giving up: the
/// controller may still be coming up when the guest boots.
pub const CONNECT_RETRIES: u32 = 20;
pub const CONNECT_RETRY_DELAY: Duration = Duration::from_millis(500);

/// How long a dialing host waits before dialing again after a disconnect.
const RECONNECT_DELAY: Duration = Duration::from_secs(1);

/// A control channel endpoint, as given to `--control`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ControlEndpoint {
    /// Dial the hypervisor host on this vsock port.
    Vsock { port: u32 },
    /// Dial a Unix socket.
    Unix(PathBuf),
    /// Listen on a Unix socket.
    Listen(PathBuf),
}

impl FromStr for ControlEndpoint {
    type Err = anyhow::Error;

    fn from_str(s: &str) -> anyhow::Result<Self> {
        let Some((scheme, rest)) = s.split_once(':') else {
            bail!("expected vsock:<port>, unix:<path> or listen:<path>, got '{s}'");
        };
        if rest.is_empty() {
            bail!(
                "'{s}' is missing its {}",
                if scheme == "vsock" { "port" } else { "path" }
            );
        }
        match scheme {
            "vsock" => Ok(Self::Vsock {
                port: rest
                    .parse()
                    .with_context(|| format!("invalid vsock port '{rest}'"))?,
            }),
            "unix" => Ok(Self::Unix(PathBuf::from(rest))),
            "listen" => Ok(Self::Listen(PathBuf::from(rest))),
            other => bail!("unknown control scheme '{other}': use vsock, unix or listen"),
        }
    }
}

impl fmt::Display for ControlEndpoint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Vsock { port } => write!(f, "vsock:{port}"),
            Self::Unix(path) => write!(f, "unix:{}", path.display()),
            Self::Listen(path) => write!(f, "listen:{}", path.display()),
        }
    }
}

impl ControlEndpoint {
    /// Dial once. `Listen` is not dialed; see [`ControlListener::bind`].
    pub fn connect(&self) -> std::io::Result<UnixStream> {
        let stream = match self {
            Self::Vsock { port } => match std::env::var(VSOCK_PATH_ENV) {
                Ok(prefix) if !prefix.is_empty() => {
                    std::os::unix::net::UnixStream::connect(format!("{prefix}_{port}"))?
                }
                _ => connect_vsock(*port)?,
            },
            Self::Unix(path) => std::os::unix::net::UnixStream::connect(path)?,
            Self::Listen(_) => {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    "a listen endpoint is bound, not dialed",
                ));
            }
        };
        stream.set_nonblocking(true)?;
        UnixStream::from_std(stream)
    }

    /// Dial, retrying while the controller comes up.
    pub async fn connect_with_retry(&self) -> anyhow::Result<UnixStream> {
        let mut attempt = 1;
        loop {
            match self.connect() {
                Ok(stream) => return Ok(stream),
                Err(e) if attempt < CONNECT_RETRIES => {
                    debug!(endpoint = %self, attempt, "control connect failed: {e}");
                    attempt += 1;
                    tokio::time::sleep(CONNECT_RETRY_DELAY).await;
                }
                Err(e) => {
                    return Err(e).with_context(|| {
                        format!("failed to connect to {self} after {CONNECT_RETRIES} attempts")
                    });
                }
            }
        }
    }
}

/// A bound `listen:` socket, removed again when dropped.
pub struct ControlListener {
    listener: UnixListener,
    path: PathBuf,
}

impl ControlListener {
    /// Bind `path` with mode 0600: whoever can connect can run code on this
    /// host. A socket left behind by a host that is gone is replaced; one a
    /// live host still serves is an error.
    pub async fn bind(path: &Path) -> anyhow::Result<Self> {
        if path.exists() {
            if UnixStream::connect(path).await.is_ok() {
                bail!("{} is already served by another host", path.display());
            }
            use std::os::unix::fs::FileTypeExt as _;
            let file_type = std::fs::symlink_metadata(path)?.file_type();
            if !file_type.is_socket() {
                bail!("{} exists and is not a socket", path.display());
            }
            warn!(path = %path.display(), "replacing a stale control socket");
            std::fs::remove_file(path)
                .with_context(|| format!("failed to remove {}", path.display()))?;
        }
        if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("failed to create {}", parent.display()))?;
        }
        let listener = UnixListener::bind(path)
            .with_context(|| format!("failed to listen on {}", path.display()))?;
        let listener = Self {
            listener,
            path: path.to_path_buf(),
        };
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))
            .with_context(|| format!("failed to restrict {}", path.display()))?;
        Ok(listener)
    }

    pub async fn accept(&self) -> std::io::Result<UnixStream> {
        self.listener.accept().await.map(|(stream, _)| stream)
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for ControlListener {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

/// Serve `endpoint` until `shutdown` resolves: bind and accept for `listen:`,
/// dial (and dial again after every disconnect) otherwise. Fails only when the
/// endpoint cannot be bound or reached at all.
pub async fn serve(
    endpoint: &ControlEndpoint,
    bus: CommandBus,
    link: ControllerLink,
    shutdown: impl Future<Output = ()>,
) -> anyhow::Result<()> {
    match endpoint {
        ControlEndpoint::Listen(path) => {
            let listener = ControlListener::bind(path).await?;
            info!(path = %listener.path().display(), "listening for controllers");
            listen(&listener, bus, link, shutdown).await
        }
        _ => dial(endpoint, bus, link, shutdown).await,
    }
}

/// Dial `endpoint` and serve it, dialing again whenever the controller goes
/// away, until `shutdown` resolves.
pub async fn dial(
    endpoint: &ControlEndpoint,
    bus: CommandBus,
    link: ControllerLink,
    shutdown: impl Future<Output = ()>,
) -> anyhow::Result<()> {
    let mut shutdown = pin!(shutdown);
    loop {
        let stream = tokio::select! {
            stream = endpoint.connect_with_retry() => stream?,
            () = &mut shutdown => return Ok(()),
        };
        info!(%endpoint, "connected to the controller");
        tokio::select! {
            served = serve_connection(&bus, &link, stream) => match served {
                Ok(()) => info!(%endpoint, "controller disconnected"),
                Err(e) => warn!(%endpoint, "control channel failed: {e:#}"),
            },
            () = &mut shutdown => return Ok(()),
        }
        tokio::select! {
            () = tokio::time::sleep(RECONNECT_DELAY) => {}
            () = &mut shutdown => return Ok(()),
        }
    }
}

/// Serve every controller that connects to `listener`, each connection on
/// its own task, until `shutdown` resolves. Returning aborts the connections
/// still open, which releases their handles on the bus.
pub async fn listen(
    listener: &ControlListener,
    bus: CommandBus,
    link: ControllerLink,
    shutdown: impl Future<Output = ()>,
) -> anyhow::Result<()> {
    let mut shutdown = pin!(shutdown);
    let mut connections = JoinSet::new();
    loop {
        tokio::select! {
            accepted = listener.accept() => match accepted {
                Ok(stream) => {
                    debug!("controller connected");
                    let bus = bus.clone();
                    let link = link.clone();
                    connections.spawn(async move {
                        if let Err(e) = serve_connection(&bus, &link, stream).await {
                            warn!("control connection failed: {e:#}");
                        }
                    });
                }
                Err(e) => warn!("failed to accept a controller: {e}"),
            },
            // Reap finished connections so the set does not grow forever.
            Some(_) = connections.join_next() => {}
            () = &mut shutdown => return Ok(()),
        }
    }
}

/// Serve one connection until the peer closes it: its commands are carried
/// out one at a time, in order, and the host's own requests go out on it
/// while it is attached to `link`.
///
/// Frames are read ahead of the command being carried out. A command may wait
/// on a host request (a start waits on the workload's first credentials), and
/// the answer to that request arrives on this same connection, so reading
/// cannot wait for the command. Commands read ahead queue without bound; the
/// controller is trusted, and one that pipelines faster than the host works
/// only grows that queue.
pub async fn serve_connection<S>(
    bus: &CommandBus,
    link: &ControllerLink,
    stream: S,
) -> anyhow::Result<()>
where
    S: AsyncRead + AsyncWrite,
{
    let (reader, writer) = tokio::io::split(stream);
    let mut reader: MsgReader<_, ControlRequest> = MsgReader::new(reader);
    let mut writer = MsgWriter::new(writer);
    let (outbox, mut outgoing) = tokio::sync::mpsc::unbounded_channel::<ControlResponse>();
    let (queue, mut queued) = tokio::sync::mpsc::unbounded_channel::<ControlRequest>();
    let attached = link.attach(outbox.clone());

    let read = async move {
        while let Some(request) = reader.read().await.context("reading a request")? {
            match request.body {
                Some(control_request::Body::Issued(answer)) => {
                    if !link.answer(&request.id, answer) {
                        debug!(request.id, "an issuance answer matched no waiting request");
                    }
                }
                _ => {
                    // The worker only stops once the connection is failing.
                    if queue.send(request).is_err() {
                        break;
                    }
                }
            }
        }
        anyhow::Ok(())
    };
    let work = async move {
        while let Some(request) = queued.recv().await {
            let response = bus.call(request).await?;
            if outbox.send(response).is_err() {
                break;
            }
        }
        anyhow::Ok(())
    };
    // Once the peer has closed and every command read is answered, detach:
    // that drops the last sender, so the writer drains and ends.
    let answer_all = async move {
        tokio::try_join!(read, work)?;
        drop(attached);
        anyhow::Ok(())
    };
    let write = async move {
        while let Some(message) = outgoing.recv().await {
            writer.write(&message).await.context("writing a response")?;
        }
        anyhow::Ok(())
    };
    tokio::try_join!(answer_all, write)?;
    Ok(())
}

/// Dial AF_VSOCK on the hypervisor host. The fd is an ordinary stream
/// socket, so it is handed out as a `UnixStream`.
#[cfg(target_os = "linux")]
fn connect_vsock(port: u32) -> std::io::Result<std::os::unix::net::UnixStream> {
    use std::os::fd::{FromRawFd as _, OwnedFd};

    // SAFETY: `socket` returns a new fd or -1; on success nothing else owns it,
    // so `OwnedFd` takes sole ownership and closes it on every path below.
    let fd = unsafe { libc::socket(libc::AF_VSOCK, libc::SOCK_STREAM | libc::SOCK_CLOEXEC, 0) };
    if fd < 0 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: see above.
    let fd = unsafe { OwnedFd::from_raw_fd(fd) };

    // SAFETY: an all-zero sockaddr_vm is a valid value of the struct.
    let mut addr: libc::sockaddr_vm = unsafe { std::mem::zeroed() };
    addr.svm_family = libc::AF_VSOCK as libc::sa_family_t;
    addr.svm_port = port;
    addr.svm_cid = VSOCK_HOST_CID;

    use std::os::fd::AsRawFd as _;
    // SAFETY: the pointer and length describe `addr`, which outlives the call.
    let ret = unsafe {
        libc::connect(
            fd.as_raw_fd(),
            std::ptr::from_ref(&addr).cast::<libc::sockaddr>(),
            std::mem::size_of::<libc::sockaddr_vm>() as libc::socklen_t,
        )
    };
    if ret < 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(std::os::unix::net::UnixStream::from(fd))
}

#[cfg(not(target_os = "linux"))]
fn connect_vsock(_port: u32) -> std::io::Result<std::os::unix::net::UnixStream> {
    Err(std::io::Error::new(
        std::io::ErrorKind::Unsupported,
        format!("AF_VSOCK is Linux-only; set {VSOCK_PATH_ENV} to a Unix socket path prefix"),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host_control::envelope::control_response;

    #[test]
    fn endpoints_parse_and_display_round_trip() {
        for s in [
            "vsock:5000",
            "unix:/run/controller.sock",
            "listen:/tmp/x/host.sock",
        ] {
            assert_eq!(s.parse::<ControlEndpoint>().unwrap().to_string(), s);
        }
        assert_eq!(
            "vsock:5000".parse::<ControlEndpoint>().unwrap(),
            ControlEndpoint::Vsock { port: 5000 }
        );
    }

    #[test]
    fn bad_endpoints_are_rejected() {
        for s in ["5000", "vsock:", "vsock:x", "tcp:1.2.3.4:5", "unix:"] {
            assert!(s.parse::<ControlEndpoint>().is_err(), "{s}");
        }
    }

    #[tokio::test]
    async fn listen_socket_is_private_replaces_stale_and_is_removed() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sub/host.sock");

        let listener = ControlListener::bind(&path).await.unwrap();
        let mode = std::fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
        // A live socket is not taken over.
        assert!(ControlListener::bind(&path).await.is_err());
        // Dropping it removes the socket file.
        drop(listener);
        assert!(!path.exists());
        // A stale one is replaced: std leaves the file behind when its
        // listener closes.
        drop(std::os::unix::net::UnixListener::bind(&path).unwrap());
        assert!(path.exists());
        let again = ControlListener::bind(&path).await.unwrap();
        drop(again);
        assert!(!path.exists());
    }

    #[tokio::test]
    async fn listen_refuses_a_path_that_is_not_a_socket() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("file");
        std::fs::write(&path, "x").unwrap();
        assert!(ControlListener::bind(&path).await.is_err());
    }

    #[tokio::test]
    async fn vsock_dials_the_hybrid_unix_socket_when_asked() {
        // Isolated from the rest of the suite's env by using a unique prefix
        // only this test reads.
        let dir = tempfile::tempdir().unwrap();
        let prefix = dir.path().join("vm");
        let listener = UnixListener::bind(format!("{}_5000", prefix.display())).unwrap();
        // SAFETY: no other test reads or writes MESHX_VSOCK_PATH.
        unsafe { std::env::set_var(VSOCK_PATH_ENV, &prefix) };
        let dialed = ControlEndpoint::Vsock { port: 5000 }.connect();
        unsafe { std::env::remove_var(VSOCK_PATH_ENV) };
        dialed.unwrap();
        listener.accept().await.unwrap();
    }

    use super::super::bus;
    use super::super::core::tests::{core, start_request, start_status, workload};
    use crate::dev_utils::fake_host::FakeHost;
    use wash_runtime::washlet::types::v2;

    #[tokio::test]
    async fn a_listening_host_serves_several_controllers_through_one_bus() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("host.sock");
        let host = FakeHost::default();
        let core = core(&host);
        let (bus, commands) = bus::channel(8);
        let (stop_tx, stop_rx) = tokio::sync::oneshot::channel::<()>();
        let endpoint = ControlEndpoint::Listen(path.clone());

        let controllers = async {
            // The listener binds inside `serve`; wait for its socket.
            while !path.exists() {
                tokio::task::yield_now().await;
            }
            let mut connections = Vec::new();
            for name in ["one", "two"] {
                let stream = ControlEndpoint::Unix(path.clone()).connect().unwrap();
                let (reader, writer) = tokio::io::split(stream);
                let reader: MsgReader<_, ControlResponse> = MsgReader::new(reader);
                let mut writer = MsgWriter::new(writer);
                writer
                    .write(&start_request(name, workload(name)))
                    .await
                    .unwrap();
                connections.push((reader, writer, name));
            }
            for (reader, _writer, name) in &mut connections {
                let response = reader.read().await.unwrap().unwrap();
                assert_eq!(response.id, *name);
                assert_eq!(
                    start_status(&response).workload_state(),
                    v2::WorkloadState::Running
                );
            }
            stop_tx.send(()).unwrap();
        };
        let transport = async move {
            serve(&endpoint, bus, ControllerLink::new(), async {
                let _ = stop_rx.await;
            })
            .await
        };
        // The core ends once the transport, and with it every bus handle, is gone.
        let (served, (), ()) = tokio::join!(transport, core.run(commands), controllers);
        served.unwrap();

        let mut names = host.started_names();
        names.sort();
        assert_eq!(names, ["one", "two"]);
        assert!(!path.exists(), "the socket is removed on shutdown");
    }

    #[tokio::test]
    async fn a_dialing_host_reconnects_after_its_controller_goes_away() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("controller.sock");
        let controller = UnixListener::bind(&path).unwrap();
        let host = FakeHost::default();
        let core = core(&host);
        let (bus, commands) = bus::channel(8);
        let (stop_tx, stop_rx) = tokio::sync::oneshot::channel::<()>();

        let controller = async {
            for name in ["first", "second"] {
                let (stream, _) = controller.accept().await.unwrap();
                let (reader, writer) = tokio::io::split(stream);
                let mut reader: MsgReader<_, ControlResponse> = MsgReader::new(reader);
                let mut writer = MsgWriter::new(writer);
                writer
                    .write(&start_request(name, workload(name)))
                    .await
                    .unwrap();
                assert_eq!(reader.read().await.unwrap().unwrap().id, name);
                // Dropping both halves hangs up; the host dials again.
            }
            stop_tx.send(()).unwrap();
        };
        let endpoint = ControlEndpoint::Unix(path.clone());
        let transport = async move {
            serve(&endpoint, bus, ControllerLink::new(), async {
                let _ = stop_rx.await;
            })
            .await
        };
        let (served, (), ()) = tokio::join!(transport, core.run(commands), controller);
        served.unwrap();
        assert_eq!(host.started_names(), ["first", "second"]);
    }

    #[tokio::test]
    async fn an_in_process_caller_uses_the_same_bus() {
        let host = FakeHost::default();
        let core = core(&host);
        let (bus, commands) = bus::channel(1);
        let caller = async move {
            let response = bus
                .call(start_request("local", workload("local")))
                .await
                .unwrap();
            assert_eq!(response.id, "local");
        };
        tokio::join!(core.run(commands), caller);
        assert_eq!(host.started_names(), ["local"]);
    }

    /// A command that waits on a host request must not stop the connection
    /// from reading the answer to it.
    #[tokio::test]
    async fn a_command_can_wait_on_a_host_request_over_its_own_connection() {
        use crate::host_control::envelope::{IssueRequest, IssueResponse, issue_response};

        let link = ControllerLink::new();
        let (bus, mut commands) = bus::channel(8);
        // A core whose every command first asks the controller something,
        // as a start waits on its workload's first credentials.
        let core = {
            let link = link.clone();
            async move {
                while let Some(command) = commands.recv().await {
                    let answer = link
                        .issue(
                            IssueRequest {
                                workload_id: command.request.id.clone(),
                                ..Default::default()
                            },
                            Duration::from_secs(10),
                        )
                        .await
                        .unwrap();
                    let Some(issue_response::Result::Jwt(token)) = answer.result else {
                        panic!("unexpected answer {answer:?}");
                    };
                    let _ = command.reply.send(ControlResponse {
                        id: command.request.id,
                        error: token,
                        ..Default::default()
                    });
                }
            }
        };

        let (host_side, controller_side) = UnixStream::pair().unwrap();
        let controller = async move {
            let (reader, writer) = tokio::io::split(controller_side);
            let mut reader: MsgReader<_, ControlResponse> = MsgReader::new(reader);
            let mut writer = MsgWriter::new(writer);
            for id in ["a", "b"] {
                writer
                    .write(&ControlRequest {
                        id: id.into(),
                        body: Some(control_request::Body::Status(Default::default())),
                        ..Default::default()
                    })
                    .await
                    .unwrap();
            }
            for id in ["a", "b"] {
                // First the host's question about this command...
                let question = reader.read().await.unwrap().unwrap();
                let Some(control_response::Body::Issue(asked)) = question.body else {
                    panic!("expected a host request, got {question:?}");
                };
                assert_eq!(asked.workload_id, id);
                writer
                    .write(&ControlRequest {
                        id: question.id,
                        body: Some(control_request::Body::Issued(IssueResponse {
                            result: Some(issue_response::Result::Jwt(format!("token-{id}"))),
                        })),
                        ..Default::default()
                    })
                    .await
                    .unwrap();
                // ...then the command's own answer, in order.
                let answered = reader.read().await.unwrap().unwrap();
                assert_eq!(answered.id, id);
                assert_eq!(answered.error, format!("token-{id}"));
            }
        };
        let serving = async {
            serve_connection(&bus, &link, host_side).await.unwrap();
            drop(bus);
        };
        let ((), (), ()) = tokio::join!(serving, core, controller);
    }
}
