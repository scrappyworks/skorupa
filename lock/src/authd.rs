//! The authentication broker's side of the `pwcheck` socket.

use std::io::{self, Read};
use std::net::Shutdown;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::time::{Duration, Instant};

use rustix::net::{
    AddressFamily, SocketAddrUnix, SocketFlags, SocketType, connect, socket_with, sockopt,
};
use skorupa_protocol::password::Password;
use skorupa_protocol::{Outcome, Verdict};

use crate::pam::WorkerOutcome;
use crate::password::PasswordBuffer;

mod challenge;
mod serve;
pub use challenge::Challenges;
pub use serve::{ATTEMPT_LIMIT, NotAConnection, ServeError, adopt, receive_challenge, serve};

/// Sends one password frame on a fresh `pwcheck` connection, half-closes it
/// and reads the single reply byte. Every I/O step is bounded by `deadline`.
/// Returns `None` for a timeout, an I/O error, a reset, or any reply other
/// than exactly one known byte followed by EOF.
#[must_use]
pub fn ask_pwcheck(
    mut stream: UnixStream,
    password: &Password<'_>,
    deadline: Instant,
) -> Option<WorkerOutcome> {
    stream.set_write_timeout(Some(remaining(deadline)?)).ok()?;
    PasswordBuffer::default()
        .write_to(&mut stream, password)
        .ok()?;
    stream.shutdown(Shutdown::Write).ok()?;
    let mut reply = [0; 2];
    let mut len = 0;
    loop {
        stream.set_read_timeout(Some(remaining(deadline)?)).ok()?;
        match stream.read(reply.get_mut(len..)?) {
            Ok(0) => break,
            Ok(count) if len + count < reply.len() => len += count,
            Ok(_) | Err(_) => return None,
        }
    }
    // A reply completed after the deadline is no reply.
    remaining(deadline)?;
    match reply.get(..len)? {
        [0] => Some(WorkerOutcome::Accepted),
        [1] => Some(WorkerOutcome::Denied),
        [2] => Some(WorkerOutcome::Unavailable),
        _ => None,
    }
}

/// Connects to the `pwcheck` socket at `path`. On Linux `SO_SNDTIMEO` bounds
/// an `AF_UNIX` connect that waits for a full backlog, so this returns by
/// `deadline`.
///
/// # Errors
/// Returns the socket error, `TimedOut` if the deadline has already passed,
/// or `WouldBlock` if the backlog stayed full until it.
pub fn connect_pwcheck(path: &Path, deadline: Instant) -> io::Result<UnixStream> {
    let left = remaining(deadline).ok_or(io::ErrorKind::TimedOut)?;
    let socket = socket_with(
        AddressFamily::UNIX,
        SocketType::STREAM,
        SocketFlags::CLOEXEC,
        None,
    )?;
    sockopt::set_socket_timeout(&socket, sockopt::Timeout::Send, Some(left))?;
    connect(&socket, &SocketAddrUnix::new(path)?)?;
    // The timeout was sampled before the call; a late connection is refused.
    remaining(deadline).ok_or(io::ErrorKind::TimedOut)?;
    Ok(UnixStream::from(socket))
}

/// Only an accepted check grants. Denial, unavailability and any failure to
/// get a valid reply keep the session locked (REQ-AUTH-003).
#[must_use]
pub fn verdict_outcome(reply: Option<WorkerOutcome>) -> Outcome {
    match reply {
        Some(WorkerOutcome::Accepted) => Outcome::Granted,
        Some(WorkerOutcome::Denied | WorkerOutcome::Unavailable) | None => Outcome::Denied,
    }
}

/// Judges the held challenge once (REQ-AUTH-018, REQ-AUTH-019): claims its
/// check, reads one password frame and EOF from the channel admitted with it, asks
/// `pwcheck` through `connect` and returns the verdict for that binding.
/// `None` only if no unclaimed challenge is held; the channel is then left
/// unread. A bad credential or any `pwcheck` failure is a denial. `deadline`
/// bounds both the read and the `pwcheck` exchange.
#[must_use]
pub fn judge(
    challenges: &mut Challenges,
    connect: impl FnOnce() -> io::Result<UnixStream>,
    deadline: Instant,
) -> Option<Verdict> {
    let (challenge, credential) = challenges.claim_check()?;
    let reply = PasswordBuffer::default()
        .read_socket_request_with(&credential, deadline, |password| {
            ask_pwcheck(connect().ok()?, &password, deadline)
        })
        .ok()
        .flatten();
    Some(challenge.verdict(verdict_outcome(reply)))
}

/// Time left before `deadline`; `None` once it has passed, because a zero
/// socket timeout would mean "wait forever".
fn remaining(deadline: Instant) -> Option<Duration> {
    deadline
        .checked_duration_since(Instant::now())
        .filter(|left| !left.is_zero())
}

#[cfg(test)]
#[path = "authd_tests.rs"]
mod tests;
