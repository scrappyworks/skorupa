//! VM stand-in for the `authd` process (REQ-AUTH-018, REQ-AUTH-019).
//!
//! Usage: `skorupa-authd-vm CONTROL` with the compositor's private channel on
//! stdin and stdout. It runs the real `Challenges` and `judge` against the
//! installed `pwcheck` socket. Until `lock/ui` exists, the credential channel
//! for attempt N is the one connection accepted on `CONTROL/credential-N.sock`,
//! an endpoint that exists only while that attempt waits for it.

use std::error::Error;
use std::fs;
use std::io::{self, Read, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use rustix::event::{PollFd, PollFlags, Timespec, poll};
use skorupa_lock::authd::{Challenges, connect_pwcheck, judge};
use skorupa_protocol::{MAX_FRAME_LEN, Message, Outcome, PREFIX_LEN, decode, frame_len};

const PWCHECK: &str = "/run/skorupa-pwcheck.sock";
/// Bounds the credential read and the `pwcheck` exchange of one attempt.
const ATTEMPT_LIMIT: Duration = Duration::from_secs(10);
/// How long an attempt's endpoint waits for its one connection, standing in
/// for the time a user has to type.
const CREDENTIAL_LIMIT: Duration = Duration::from_secs(60);

fn main() -> Result<(), Box<dyn Error>> {
    let control = PathBuf::from(std::env::args_os().nth(1).ok_or("expected CONTROL")?);
    let mut input = io::stdin().lock();
    let mut output = io::stdout().lock();
    let mut challenges = Challenges::default();
    let mut number = 0;
    loop {
        let mut bytes = [0; MAX_FRAME_LEN];
        let mut prefix = [0; PREFIX_LEN];
        input.read_exact(&mut prefix)?;
        let len = frame_len(prefix)?;
        bytes[..PREFIX_LEN].copy_from_slice(&prefix);
        input.read_exact(&mut bytes[PREFIX_LEN..len])?;
        let (Message::Challenge(challenge), _) = decode(&bytes[..len])? else {
            return Err("unexpected message from the compositor".into());
        };
        if !challenges.would_admit(&challenge) {
            continue;
        }
        number += 1;
        let typing = Instant::now() + CREDENTIAL_LIMIT;
        let Some(credential) = credential_channel(&control, number, typing)? else {
            continue;
        };
        if !challenges.admit(challenge, credential) {
            return Err("an admissible challenge was refused".into());
        }
        let deadline = Instant::now() + ATTEMPT_LIMIT;
        let Some(verdict) = judge(
            &mut challenges,
            || connect_pwcheck(Path::new(PWCHECK), deadline),
            deadline,
        ) else {
            continue;
        };
        let len = Message::Verdict(verdict).encode(&mut bytes)?;
        output.write_all(&bytes[..len])?;
        output.flush()?;
        let label = match verdict.outcome {
            Outcome::Granted => "granted",
            Outcome::Denied => "denied",
        };
        fs::write(control.join(format!("verdict-{number}-{label}")), [])?;
    }
}

/// Opens the endpoint for attempt `number`, announces the challenge and takes
/// at most one connection before `deadline`. The endpoint is gone afterwards,
/// so a client that comes late, or for an earlier attempt, reaches nothing.
fn credential_channel(
    control: &Path,
    number: u32,
    deadline: Instant,
) -> io::Result<Option<UnixStream>> {
    let path = control.join(format!("credential-{number}.sock"));
    let listener = UnixListener::bind(&path)?;
    listener.set_nonblocking(true)?;
    fs::write(control.join(format!("challenge-{number}")), [])?;
    let accepted = accept_by(&listener, deadline);
    fs::remove_file(&path)?;
    accepted
}

fn accept_by(listener: &UnixListener, deadline: Instant) -> io::Result<Option<UnixStream>> {
    loop {
        let Some(left) = deadline
            .checked_duration_since(Instant::now())
            .filter(|left| !left.is_zero())
        else {
            return Ok(None);
        };
        let timeout = Timespec::try_from(left).map_err(io::Error::other)?;
        let mut events = [PollFd::new(listener, PollFlags::IN)];
        match poll(&mut events, Some(&timeout)) {
            Ok(_) | Err(rustix::io::Errno::INTR) => {}
            Err(error) => return Err(error.into()),
        }
        match listener.accept() {
            Ok((stream, _)) => {
                // A connection accepted from a nonblocking listener is
                // blocking on Linux; `judge` bounds its reads itself.
                return Ok(Some(stream));
            }
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {}
            Err(error) => return Err(error),
        }
    }
}
