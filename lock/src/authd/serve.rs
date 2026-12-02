use std::io::{self, IoSliceMut, Write};
use std::mem::MaybeUninit;
use std::os::fd::OwnedFd;
use std::os::unix::net::UnixStream;
use std::time::{Duration, Instant};

use rustix::event::{PollFd, PollFlags, poll};
use rustix::net::{
    RecvAncillaryBuffer, RecvAncillaryMessage, RecvFlags, SocketType, recvmsg, sockopt,
};
use rustix::time::{
    ClockId, Itimerspec, TimerfdClockId, TimerfdFlags, TimerfdTimerFlags, Timespec, clock_gettime,
    timerfd_create, timerfd_settime,
};
use skorupa_protocol::{
    Challenge, DecodeError, MAX_FRAME_LEN, Message, PREFIX_LEN, decode, frame_len,
};

use super::{Challenges, judge};

/// Per attempt: credential read and `pwcheck`, inside the compositor's 30 s.
pub const ATTEMPT_LIMIT: Duration = Duration::from_secs(25);
/// A compositor that takes no verdict in this time loses `authd`.
const SEND_LIMIT: Duration = Duration::from_secs(5);
/// Time for the rest of a frame after its first bytes.
const FRAME_LIMIT: Duration = Duration::from_secs(5);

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

impl From<rustix::io::Errno> for ServeError {
    fn from(error: rustix::io::Errno) -> Self {
        Self::Io(error.into())
    }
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

/// Serves one compositor connection until it closes: each challenge arrives
/// with the one descriptor of its credential channel (REQ-AUTH-018). `Ok`
/// means the compositor closed the connection between frames.
///
/// # Errors
/// Returns the first connection or protocol failure; the caller must exit.
pub fn serve(
    compositor: &UnixStream,
    mut pwcheck: impl FnMut(Instant) -> io::Result<UnixStream>,
    limit: Duration,
) -> Result<(), ServeError> {
    compositor.set_nonblocking(false)?;
    compositor.set_read_timeout(None)?;
    compositor.set_write_timeout(Some(SEND_LIMIT))?;
    let mut challenges = Challenges::default();
    while let Some((challenge, credential)) = receive_challenge(compositor, FRAME_LIMIT)? {
        if !challenges.admit(challenge, credential) {
            continue;
        }
        let deadline = Instant::now() + limit;
        // A compositor that has gone invalidates the attempt: no check is
        // dispatched for it (REQ-AUTH-018).
        let connect = || {
            if disconnected(compositor)? {
                return Err(io::ErrorKind::ConnectionAborted.into());
            }
            pwcheck(deadline)
        };
        let Some(verdict) = judge(&mut challenges, connect, deadline) else {
            continue;
        };
        let mut bytes = [0; MAX_FRAME_LEN];
        let len = Message::Verdict(verdict)
            .encode(&mut bytes)
            .map_err(|_| ServeError::Protocol)?;
        let mut channel = compositor;
        if channel.write(&bytes[..len])? != len {
            return Err(io::Error::from(io::ErrorKind::WriteZero).into());
        }
    }
    Ok(())
}

/// Whether the compositor has closed the connection in both directions or it
/// failed. A half-close is not a disconnect: the compositor may still read.
fn disconnected(compositor: &UnixStream) -> io::Result<bool> {
    let mut events = [PollFd::new(compositor, PollFlags::empty())];
    poll(&mut events, Some(&Timespec::default()))?;
    Ok(events[0]
        .revents()
        .intersects(PollFlags::HUP | PollFlags::ERR | PollFlags::NVAL))
}

/// The next challenge with the one descriptor sent with it, a connected
/// `AF_UNIX` stream (REQ-AUTH-018); `None` at a clean end of the connection.
/// The wait for a frame is idle; once its first bytes arrive the rest is due
/// within `limit`.
///
/// # Errors
/// Returns a connection failure, a late or malformed frame, a message that is
/// not a challenge, or any descriptor count but one, over the whole frame. The
/// caller must then drop the connection.
pub fn receive_challenge(
    compositor: &UnixStream,
    limit: Duration,
) -> Result<Option<(Challenge, UnixStream)>, ServeError> {
    let mut bytes = [0; MAX_FRAME_LEN];
    let mut fds = Vec::new();
    // One byte: an inherited low-water mark must not delay the deadline.
    let first = recv(compositor, &mut bytes[..1], &mut fds, RecvFlags::empty())?;
    if first == 0 {
        return Ok(None);
    }
    // The frame is due `limit` after the first byte: sample the clock at once,
    // then arm an absolute kernel timer that wakes every wait below. A zero
    // limit would disarm the timer, so it is refused.
    let base = clock_gettime(ClockId::Monotonic);
    let invalid = || io::Error::from(io::ErrorKind::InvalidInput);
    let offset = Timespec::try_from(limit).map_err(|_| invalid())?;
    let at = base.checked_add(offset).filter(|_| !limit.is_zero());
    let it_value = at.ok_or_else(invalid)?;
    let timer = timerfd_create(TimerfdClockId::Monotonic, TimerfdFlags::CLOEXEC)?;
    let start = Itimerspec {
        it_interval: Timespec::default(),
        it_value,
    };
    timerfd_settime(&timer, TimerfdTimerFlags::ABSTIME, &start)?;
    fill(
        compositor,
        &mut bytes[first..PREFIX_LEN],
        &mut fds,
        (&timer, it_value),
    )?;
    let prefix = [bytes[0], bytes[1], bytes[2], bytes[3]];
    let len = frame_len(prefix).map_err(|_: DecodeError| ServeError::Protocol)?;
    fill(
        compositor,
        &mut bytes[PREFIX_LEN..len],
        &mut fds,
        (&timer, it_value),
    )?;
    match (decode(&bytes[..len]), fds.pop(), fds.is_empty()) {
        (Ok((Message::Challenge(challenge), _)), Some(fd), true) => {
            let stream = adopt(fd).map_err(|_| ServeError::Descriptors)?;
            Ok(Some((challenge, stream)))
        }
        (Ok((Message::Challenge(_), _)), ..) => Err(ServeError::Descriptors),
        _ => Err(ServeError::Protocol),
    }
}

/// Reads exactly `buf` before `timer` fires, keeping the descriptors it
/// carries. An interrupted wait is an error, not another wait.
fn fill(
    compositor: &UnixStream,
    mut buf: &mut [u8],
    fds: &mut Vec<OwnedFd>,
    (timer, due): (&OwnedFd, Timespec),
) -> Result<(), ServeError> {
    while !buf.is_empty() {
        let mut events = [
            PollFd::new(timer, PollFlags::IN),
            PollFd::new(compositor, PollFlags::IN),
        ];
        poll(&mut events, None)?;
        if !events[0].revents().is_empty() {
            return Err(io::Error::from(io::ErrorKind::TimedOut).into());
        }
        let count = recv(compositor, buf, fds, RecvFlags::DONTWAIT)?;
        if count == 0 {
            return Err(io::Error::from(io::ErrorKind::UnexpectedEof).into());
        }
        buf = &mut buf[count..];
    }
    // A last read that completes after the deadline is no frame. The clock
    // decides: the timer's expiry may not have run yet.
    let now = clock_gettime(ClockId::Monotonic);
    if (now.tv_sec, now.tv_nsec) >= (due.tv_sec, due.tv_nsec) {
        return Err(io::Error::from(io::ErrorKind::TimedOut).into());
    }
    Ok(())
}

/// One `recvmsg`; a second descriptor or a truncated list is an error.
fn recv(
    compositor: &UnixStream,
    buf: &mut [u8],
    fds: &mut Vec<OwnedFd>,
    flags: RecvFlags,
) -> Result<usize, ServeError> {
    let mut space = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(2))];
    let mut control = RecvAncillaryBuffer::new(&mut space);
    let mut slices = [IoSliceMut::new(buf)];
    let flags = flags | RecvFlags::CMSG_CLOEXEC;
    let received = recvmsg(compositor, &mut slices, &mut control, flags)?;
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
