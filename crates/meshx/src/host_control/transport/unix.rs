//! Unix sockets and vsock, for Linux and macOS.

use std::path::{Path, PathBuf};

use anyhow::{Context as _, bail};
use tokio::net::{UnixListener, UnixStream};
use tracing::warn;

use super::{ControlStream, VSOCK_PATH_ENV};

/// The vsock CID of the hypervisor host, as seen from a guest.
#[cfg(target_os = "linux")]
const VSOCK_HOST_CID: u32 = 2;

pub(super) fn dial(path: &Path) -> std::io::Result<ControlStream> {
    stream(std::os::unix::net::UnixStream::connect(path)?)
}

/// Dial the hypervisor host on `port`, or the `{prefix}_{port}` Unix socket
/// when [`VSOCK_PATH_ENV`] is set.
pub(super) fn dial_vsock(port: u32) -> std::io::Result<ControlStream> {
    let stream = match std::env::var(VSOCK_PATH_ENV) {
        Ok(prefix) if !prefix.is_empty() => {
            std::os::unix::net::UnixStream::connect(format!("{prefix}_{port}"))?
        }
        _ => connect_vsock(port)?,
    };
    self::stream(stream)
}

fn stream(stream: std::os::unix::net::UnixStream) -> std::io::Result<ControlStream> {
    stream.set_nonblocking(true)?;
    Ok(Box::new(UnixStream::from_std(stream)?))
}

/// A bound `listen:` socket, removed again when dropped.
pub(super) struct Listener {
    listener: UnixListener,
    path: PathBuf,
}

impl Listener {
    /// Bind `path` with mode 0600: whoever can connect can run code on this
    /// host. A socket left behind by a host that is gone is replaced; one a
    /// live host still serves is an error.
    pub(super) async fn bind(path: &Path) -> anyhow::Result<Self> {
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

    pub(super) async fn accept(&self) -> std::io::Result<ControlStream> {
        let (stream, _) = self.listener.accept().await?;
        Ok(Box::new(stream))
    }
}

impl Drop for Listener {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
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
