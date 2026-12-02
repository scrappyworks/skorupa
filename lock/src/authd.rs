//! The authentication broker's side of the `pwcheck` socket.

use std::io::Read;
use std::net::Shutdown;
use std::os::unix::net::UnixStream;
use std::time::{Duration, Instant};

use skorupa_protocol::Outcome;
use skorupa_protocol::password::Password;

use crate::pam::WorkerOutcome;
use crate::password::PasswordBuffer;

mod challenge;
pub use challenge::Challenges;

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
    match reply.get(..len)? {
        [0] => Some(WorkerOutcome::Accepted),
        [1] => Some(WorkerOutcome::Denied),
        [2] => Some(WorkerOutcome::Unavailable),
        _ => None,
    }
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
