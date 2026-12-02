use std::os::fd::OwnedFd;
use std::os::unix::net::UnixStream;

use rustix::net::{SocketType, sockopt};

/// The inherited descriptor is not a connected `AF_UNIX` stream socket.
#[derive(Debug)]
pub struct NotAConnection;

/// Takes the connection the launcher inherited for `authd` (REQ-AUTH-020).
///
/// # Errors
/// Returns [`NotAConnection`] for anything but a connected `AF_UNIX` stream
/// socket: a pipe, a file, a listener, a datagram socket or another family.
pub fn adopt(fd: OwnedFd) -> Result<UnixStream, NotAConnection> {
    let stream_type = sockopt::socket_type(&fd) == Ok(SocketType::STREAM);
    let listening = sockopt::socket_acceptconn(&fd).unwrap_or(true);
    let stream = UnixStream::from(fd);
    // `peer_addr` fails for an unconnected socket and for another family.
    (stream_type && !listening && stream.peer_addr().is_ok())
        .then_some(stream)
        .ok_or(NotAConnection)
}

#[cfg(test)]
#[path = "serve_tests.rs"]
mod tests;
