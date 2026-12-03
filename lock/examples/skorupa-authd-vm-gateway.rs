//! VM gateway between the compositor and the real `skorupa-authd`
//! (REQ-AUTH-018, REQ-AUTH-020).
//!
//! Usage: `skorupa-authd-vm-gateway AUTHD CONTROL` with the compositor's
//! private channel on stdin and stdout. It starts `AUTHD` on a private
//! connection and relays challenges and verdicts. Until `lock/ui` exists, the
//! credential channel for attempt N is the one connection accepted on
//! `CONTROL/credential-N.sock`, an endpoint that exists only while that
//! attempt waits for it. The gateway sends that connection to `AUTHD` with the
//! challenge, as the compositor will send the channel it gives `lock/ui`.

use std::error::Error;
use std::fs;
use std::io::{self, IoSlice, Read, Write};
use std::os::fd::AsFd;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use rustix::event::{PollFd, PollFlags, Timespec, poll};
use rustix::net::{SendAncillaryBuffer, SendAncillaryMessage, SendFlags, sendmsg};
use skorupa_lock::authd::Challenges;
use skorupa_protocol::{MAX_FRAME_LEN, Message, Outcome, PREFIX_LEN, decode, frame_len};

/// The credential connection must arrive within this time of the challenge.
/// Only this gateway waits for the connection; with a channel sent at once,
/// as the compositor will, `authd`'s own 25 s bound is the whole budget. A
/// verdict that comes after the compositor's 30 s is dropped there.
const ATTEMPT_LIMIT: Duration = Duration::from_secs(25);
/// `authd` answers within its own 25 s limit; this covers its exchange.
const VERDICT_LIMIT: Duration = Duration::from_secs(28);

/// Stops `authd` with the gateway.
struct Authd(Child);

impl Drop for Authd {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn main() -> Result<(), Box<dyn Error>> {
    let mut args = std::env::args_os().skip(1);
    let authd = args.next().ok_or("expected AUTHD")?;
    let control = PathBuf::from(args.next().ok_or("expected CONTROL")?);
    let (ours, theirs) = UnixStream::pair()?;
    let _authd = Authd(
        Command::new(authd)
            .stdin(Stdio::from(std::os::fd::OwnedFd::from(theirs)))
            .stdout(Stdio::null())
            .spawn()?,
    );
    let mut input = io::stdin().lock();
    let mut output = io::stdout().lock();
    let mut number = 0;
    let mut held = Challenges::default();
    loop {
        let mut bytes = [0; MAX_FRAME_LEN];
        let len = read_frame(&mut input, &mut bytes)?;
        let (Message::Challenge(challenge), _) = decode(&bytes[..len])? else {
            return Err("unexpected message from the compositor".into());
        };
        // A challenge authd would refuse gets no endpoint and no verdict.
        if !held.would_admit(&challenge) {
            continue;
        }
        number += 1;
        let deadline = Instant::now() + ATTEMPT_LIMIT;
        let Some(credential) = credential_channel(&control, number, deadline)? else {
            continue;
        };
        let borrowed = [credential.as_fd()];
        let mut space = [std::mem::MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(1))];
        let mut control_data = SendAncillaryBuffer::new(&mut space);
        control_data.push(SendAncillaryMessage::ScmRights(&borrowed));
        sendmsg(
            &ours,
            &[IoSlice::new(&bytes[..len])],
            &mut control_data,
            SendFlags::empty(),
        )?;
        drop(credential);
        held.admit(challenge, UnixStream::pair()?.0);
        ours.set_read_timeout(Some(VERDICT_LIMIT))?;
        let mut reply = &ours;
        let len = read_frame(&mut reply, &mut bytes)?;
        let (Message::Verdict(verdict), _) = decode(&bytes[..len])? else {
            return Err("unexpected message from authd".into());
        };
        // A verdict queued by a broker that has since gone is dropped: the
        // compositor sees only this relay's socket, so it must not rely on its
        // own disconnect check (REQ-AUTH-017).
        let mut gone = [PollFd::new(&ours, PollFlags::empty())];
        poll(&mut gone, Some(&Timespec::default()))?;
        if gone[0]
            .revents()
            .intersects(PollFlags::HUP | PollFlags::ERR | PollFlags::NVAL)
        {
            return Err("authd closed the connection".into());
        }
        output.write_all(&bytes[..len])?;
        output.flush()?;
        let label = match verdict.outcome {
            Outcome::Granted => "granted",
            Outcome::Denied => "denied",
        };
        fs::write(control.join(format!("verdict-{number}-{label}")), [])?;
    }
}

/// Reads one whole frame into `bytes` and returns its length.
fn read_frame(
    input: &mut impl Read,
    bytes: &mut [u8; MAX_FRAME_LEN],
) -> Result<usize, Box<dyn Error>> {
    let mut prefix = [0; PREFIX_LEN];
    input.read_exact(&mut prefix)?;
    let len = frame_len(prefix)?;
    bytes[..PREFIX_LEN].copy_from_slice(&prefix);
    input.read_exact(&mut bytes[PREFIX_LEN..len])?;
    Ok(len)
}

/// Opens the endpoint for attempt `number`, announces the challenge and takes
/// at most one connection before `deadline`. The endpoint is gone afterwards,
/// on every path, so a client that comes late, or for an earlier attempt,
/// reaches nothing.
fn credential_channel(
    control: &Path,
    number: u32,
    deadline: Instant,
) -> io::Result<Option<UnixStream>> {
    let endpoint = Endpoint::bind(control.join(format!("credential-{number}.sock")))?;
    fs::write(control.join(format!("challenge-{number}")), [])?;
    accept_by(&endpoint.listener, deadline)
}

/// A listening socket whose path is unlinked when it is dropped.
struct Endpoint {
    path: PathBuf,
    listener: UnixListener,
}

impl Endpoint {
    fn bind(path: PathBuf) -> io::Result<Self> {
        let listener = UnixListener::bind(&path)?;
        let endpoint = Self { path, listener };
        endpoint.listener.set_nonblocking(true)?;
        Ok(endpoint)
    }
}

impl Drop for Endpoint {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

/// The first connection before `deadline`, or `None` once it has passed. A
/// connection accepted at or after the deadline is dropped unread.
fn accept_by(listener: &UnixListener, deadline: Instant) -> io::Result<Option<UnixStream>> {
    loop {
        let Some(left) = remaining(deadline) else {
            return Ok(None);
        };
        let timeout = Timespec::try_from(left).map_err(io::Error::other)?;
        let mut events = [PollFd::new(listener, PollFlags::IN)];
        match poll(&mut events, Some(&timeout)) {
            Ok(_) | Err(rustix::io::Errno::INTR) => {}
            Err(error) => return Err(error.into()),
        }
        if remaining(deadline).is_none() {
            return Ok(None);
        }
        match listener.accept() {
            // A connection accepted from a nonblocking listener is blocking
            // on Linux; `judge` bounds its reads itself.
            Ok((stream, _)) => return Ok(remaining(deadline).map(|_| stream)),
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {}
            Err(error) => return Err(error),
        }
    }
}

fn remaining(deadline: Instant) -> Option<Duration> {
    deadline
        .checked_duration_since(Instant::now())
        .filter(|left| !left.is_zero())
}
