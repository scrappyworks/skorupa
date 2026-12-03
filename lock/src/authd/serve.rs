use std::io::{self, IoSliceMut};
use std::mem::MaybeUninit;
use std::os::fd::OwnedFd;
use std::os::unix::net::UnixStream;

use rustix::net::{
    RecvAncillaryBuffer, RecvAncillaryMessage, RecvFlags, SocketType, recvmsg, sockopt,
};
use skorupa_protocol::{
    Challenge, DecodeError, MAX_FRAME_LEN, Message, PREFIX_LEN, decode, frame_len,
};

/// Why `authd` stopped. Every one of them ends the process, which closes the
/// compositor connection (REQ-AUTH-003, REQ-AUTH-017).
#[derive(Debug)]
pub enum ServeError {
    /// The connection failed.
    Io(io::Error),
    /// The compositor sent a malformed frame or a message `authd` never takes.
    Protocol,
    /// A challenge came with no descriptor, more than one, or a truncated list.
    Descriptors,
}

impl From<io::Error> for ServeError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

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

/// The next challenge with the one descriptor sent with it, a connected
/// `AF_UNIX` stream (REQ-AUTH-018); `None` at a clean end of the connection.
///
/// # Errors
/// Returns a connection failure, a malformed frame, a message that is
/// not a challenge, or any descriptor count but one, over the whole frame. The
/// caller must then drop the connection.
pub fn receive_challenge(
    compositor: &UnixStream,
) -> Result<Option<(Challenge, UnixStream)>, ServeError> {
    let mut bytes = [0; MAX_FRAME_LEN];
    let mut fds = Vec::new();
    let first = recv(compositor, &mut bytes[..PREFIX_LEN], &mut fds)?;
    if first == 0 {
        return Ok(None);
    }
    fill(compositor, &mut bytes[first..PREFIX_LEN], &mut fds)?;
    let prefix = [bytes[0], bytes[1], bytes[2], bytes[3]];
    let len = frame_len(prefix).map_err(|_: DecodeError| ServeError::Protocol)?;
    fill(compositor, &mut bytes[PREFIX_LEN..len], &mut fds)?;
    match (decode(&bytes[..len]), fds.pop(), fds.is_empty()) {
        (Ok((Message::Challenge(challenge), _)), Some(fd), true) => {
            let stream = adopt(fd).map_err(|_| ServeError::Descriptors)?;
            Ok(Some((challenge, stream)))
        }
        (Ok((Message::Challenge(_), _)), ..) => Err(ServeError::Descriptors),
        _ => Err(ServeError::Protocol),
    }
}

/// Reads exactly `buf`, keeping the descriptors it carries.
fn fill(
    compositor: &UnixStream,
    mut buf: &mut [u8],
    fds: &mut Vec<OwnedFd>,
) -> Result<(), ServeError> {
    while !buf.is_empty() {
        let count = recv(compositor, buf, fds)?;
        if count == 0 {
            return Err(io::Error::from(io::ErrorKind::UnexpectedEof).into());
        }
        buf = &mut buf[count..];
    }
    Ok(())
}

/// One `recvmsg`; a second descriptor or a truncated list is an error.
fn recv(
    compositor: &UnixStream,
    buf: &mut [u8],
    fds: &mut Vec<OwnedFd>,
) -> Result<usize, ServeError> {
    let mut space = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(2))];
    let mut control = RecvAncillaryBuffer::new(&mut space);
    let mut slices = [IoSliceMut::new(buf)];
    let flags = RecvFlags::CMSG_CLOEXEC;
    let received = recvmsg(compositor, &mut slices, &mut control, flags)
        .map_err(|error| ServeError::Io(error.into()))?;
    for message in control.drain() {
        if let RecvAncillaryMessage::ScmRights(sent) = message {
            fds.extend(sent);
        }
    }
    if received.flags.contains(rustix::net::ReturnFlags::CTRUNC) || fds.len() > 1 {
        return Err(ServeError::Descriptors);
    }
    Ok(received.bytes)
}

#[cfg(test)]
#[path = "serve_tests.rs"]
mod tests;
