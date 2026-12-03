//! The service manager's descriptor store, over `$NOTIFY_SOCKET`.
//!
//! The delay inhibitor is stored so that it outlives a crash of the bridge:
//! logind keeps the sleep delayed until the restarted bridge decides again
//! (REQ-LOCK-027). Only this module sends descriptors, and only to the socket
//! the service manager named.

use std::io::{self, IoSlice};
use std::mem::MaybeUninit;
use std::os::fd::{AsFd, BorrowedFd};
use std::os::unix::net::UnixDatagram;

use rustix::net::{SendAncillaryBuffer, SendAncillaryMessage, SendFlags, sendmsg};

/// The name under which the inhibitor is stored.
pub const STORE_NAME: &str = "skorupa-bridge-inhibitor";

/// Stores `inhibitor`, which the manager duplicates; the caller keeps its own
/// copy. The manager keeps every descriptor sent under one name, so call this
/// only while nothing is stored, and [`remove`] before the next one: removing
/// first and storing after would leave a window in which a crash loses the
/// delay (REQ-LOCK-027). The manager is not asked to poll it: logind closing
/// its end for a restart would evict it. A sent datagram is not proof that the
/// manager accepted it; the unit's `FileDescriptorStoreMax` is checked by
/// REQ-OPS-020.
///
/// # Errors
///
/// Any error from the socket; the inhibitor then counts as not stored.
pub fn store(socket: &UnixDatagram, inhibitor: BorrowedFd<'_>) -> io::Result<()> {
    let message = format!("FDSTORE=1\nFDNAME={STORE_NAME}\nFDPOLL=0\n");
    let fds = [inhibitor];
    let mut space = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(1))];
    let mut control = SendAncillaryBuffer::new(&mut space);
    if !control.push(SendAncillaryMessage::ScmRights(&fds)) {
        return Err(io::ErrorKind::OutOfMemory.into());
    }
    sendmsg(
        socket.as_fd(),
        &[IoSlice::new(message.as_bytes())],
        &mut control,
        SendFlags::empty(),
    )?;
    Ok(())
}

/// Removes the stored inhibitor, if any.
///
/// # Errors
///
/// Any error from the socket.
pub fn remove(socket: &UnixDatagram) -> io::Result<()> {
    let message = format!("FDSTOREREMOVE=1\nFDNAME={STORE_NAME}\n");
    socket.send(message.as_bytes()).map(drop)
}
