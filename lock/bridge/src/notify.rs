//! The service manager's descriptor store, over `$NOTIFY_SOCKET`.
//!
//! The delay inhibitor is stored so that it outlives a crash of the bridge:
//! logind keeps the sleep delayed until the restarted bridge decides again
//! (REQ-LOCK-027). Only this module sends descriptors, and only to the socket
//! the service manager named.

use std::ffi::OsStr;
use std::io::{self, IoSlice};
use std::mem::MaybeUninit;
use std::os::fd::{AsFd, BorrowedFd};
use std::os::linux::net::SocketAddrExt;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::net::{SocketAddr, UnixDatagram};
use std::time::Duration;

use rustix::net::{SendAncillaryBuffer, SendAncillaryMessage, SendFlags, sendmsg};

/// How long a notification may block before the bridge gives up.
const WRITE_TIMEOUT: Duration = Duration::from_secs(2);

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

/// Connects to the socket `$NOTIFY_SOCKET` names: a path, or an abstract name
/// after a leading `@`.
///
/// # Errors
///
/// Any error from the socket, including an address that is not valid.
pub fn connect(address: &OsStr) -> io::Result<UnixDatagram> {
    let socket = UnixDatagram::unbound()?;
    // A full queue at the manager must not hold up lock and sleep events.
    socket.set_write_timeout(Some(WRITE_TIMEOUT))?;
    match address.as_bytes().strip_prefix(b"@") {
        Some(name) => socket.connect_addr(&SocketAddr::from_abstract_name(name)?)?,
        None => socket.connect(address)?,
    }
    Ok(socket)
}

/// Whether the service manager handed the stored inhibitor back to this
/// process: `$LISTEN_PID` names this process and `$LISTEN_FDNAMES` has our
/// name among the first `$LISTEN_FDS` entries. A stale environment of another
/// process does not count.
#[must_use]
pub fn handed_back(
    pid: u32,
    listen_pid: Option<&str>,
    listen_fds: Option<&str>,
    listen_names: Option<&str>,
) -> bool {
    let count = listen_fds.and_then(|fds| fds.parse::<usize>().ok());
    listen_pid.and_then(|p| p.parse::<u32>().ok()) == Some(pid)
        && count.is_some_and(|count| {
            listen_names.is_some_and(|names| names.split(':').take(count).any(|n| n == STORE_NAME))
        })
}
