//! AF_VSOCK, for a host inside a VM on Linux.
//!
//! vsock connects a guest to its hypervisor by (CID, port) rather than by
//! path. Once connected, though, it is an ordinary stream socket: reads,
//! writes, non-blocking mode and readiness work as for any other. So the fd
//! is handed to tokio as a `UnixStream`, which is only a wrapper around a
//! stream socket fd. Nothing here asks it for its addresses, the one thing
//! that would be wrong.

use std::os::fd::{AsRawFd as _, FromRawFd as _, OwnedFd};

use super::ControlStream;

/// The vsock CID of the hypervisor host, as seen from a guest.
const HOST_CID: u32 = 2;

/// Dial the hypervisor host on `port`.
pub(super) fn dial(port: u32) -> std::io::Result<ControlStream> {
    super::unix::from_std(connect(port)?.into())
}

fn connect(port: u32) -> std::io::Result<OwnedFd> {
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
    addr.svm_cid = HOST_CID;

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
    Ok(fd)
}
