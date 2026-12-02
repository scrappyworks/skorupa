//! The `skorupa-authd` process takes only an inherited connection (REQ-AUTH-020).

use std::os::fd::OwnedFd;
use std::os::unix::net::UnixStream;
use std::process::{Command, Stdio};

fn authd() -> Command {
    Command::new(env!("CARGO_BIN_EXE_skorupa-authd"))
}

#[test]
fn req_auth_020_starts_only_from_a_connection_and_no_arguments() {
    let (compositor, authd_end) = UnixStream::pair().unwrap();
    drop(compositor);
    let ok = |command: &mut Command, stdin: Stdio| command.stdin(stdin).status().unwrap().success();
    assert!(ok(
        &mut authd(),
        OwnedFd::from(authd_end.try_clone().unwrap()).into()
    ));
    assert!(!ok(authd().arg("/run/x"), OwnedFd::from(authd_end).into()));
    assert!(!ok(&mut authd(), Stdio::null()));
}
