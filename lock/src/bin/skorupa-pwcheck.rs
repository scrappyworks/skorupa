//! One-shot `pwcheck` worker (REQ-AUTH-005, REQ-AUTH-006).
//!
//! Usage: `skorupa-pwcheck SERVICE USER`, with the connected end of a private
//! Unix stream as stdin, as a socket unit with `Accept=yes` provides it. Reads
//! one password frame and EOF, runs one PAM transaction and exits with a
//! `WorkerOutcome` code. Service and user come from the unit, never from the
//! peer. The read deadline does not bound PAM; the supervisor must.

use std::io::stdin;
use std::os::fd::AsFd;
use std::os::unix::net::UnixStream;
use std::process::ExitCode;
use std::time::{Duration, Instant};

use rustix::process::{DumpableBehavior, set_dumpable_behavior};
use skorupa_lock::pam::{LinuxPam, WorkerOutcome, check_request};

/// Time for the frame and EOF after start; socket activation starts the
/// worker only once the peer has connected.
const READ_LIMIT: Duration = Duration::from_secs(1);

fn main() -> ExitCode {
    // Panic messages must not reach the journal with request state.
    std::panic::set_hook(Box::new(|_| {}));
    run().unwrap_or(WorkerOutcome::Unavailable).into()
}

fn run() -> Option<WorkerOutcome> {
    let deadline = Instant::now() + READ_LIMIT;
    // No core dump and no same-UID ptrace while the password is in memory.
    set_dumpable_behavior(DumpableBehavior::NotDumpable).ok()?;
    let mut args = std::env::args_os().skip(1);
    let (service, user) = (args.next()?, args.next()?);
    if args.next().is_some() {
        return None;
    }
    let stream = UnixStream::from(stdin().as_fd().try_clone_to_owned().ok()?);
    Some(check_request(
        stream,
        deadline,
        &mut LinuxPam,
        &service,
        &user,
    ))
}
