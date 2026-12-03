//! The authentication broker (REQ-AUTH-002, REQ-AUTH-020).
//!
//! Usage: `skorupa-authd` with the compositor's private channel, a connected
//! `AF_UNIX` stream socket, as stdin. It takes no arguments and reads no
//! environment, path or address, so only a descriptor its launcher passed can
//! carry a challenge. Each challenge brings its credential channel as the one
//! descriptor sent with it. Any failure exits and closes the channel, which
//! keeps the session locked.

use std::io::stdin;
use std::os::fd::AsFd;
use std::path::Path;
use std::process::ExitCode;

use rustix::process::{DumpableBehavior, set_dumpable_behavior};
use skorupa_lock::authd::{ATTEMPT_LIMIT, adopt, connect_pwcheck, serve};

/// The `pwcheck` socket of the NixOS module.
const PWCHECK: &str = "/run/skorupa-pwcheck.sock";

fn main() -> ExitCode {
    // Panic messages must not reach the journal with request state.
    std::panic::set_hook(Box::new(|_| {}));
    if run().is_some() {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

fn run() -> Option<()> {
    // No core dump and no same-UID ptrace while a password is in memory.
    set_dumpable_behavior(DumpableBehavior::NotDumpable).ok()?;
    if std::env::args_os().len() != 1 {
        return None;
    }
    let compositor = adopt(stdin().as_fd().try_clone_to_owned().ok()?).ok()?;
    serve(
        &compositor,
        |deadline| connect_pwcheck(Path::new(PWCHECK), deadline),
        ATTEMPT_LIMIT,
    )
    .ok()
}
