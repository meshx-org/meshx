//! Unix sockets, for Linux and macOS.

use std::path::{Path, PathBuf};

use anyhow::{Context as _, bail};
use tokio::net::{UnixListener, UnixStream};
use tracing::warn;

use super::ControlStream;

pub(super) fn dial(path: &Path) -> std::io::Result<ControlStream> {
    from_std(std::os::unix::net::UnixStream::connect(path)?)
}

/// Hand a connected std stream socket to tokio. The vsock transport uses this
/// too.
pub(super) fn from_std(stream: std::os::unix::net::UnixStream) -> std::io::Result<ControlStream> {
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
