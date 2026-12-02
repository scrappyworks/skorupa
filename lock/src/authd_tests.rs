use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::thread;
use std::time::{Duration, Instant};

use skorupa_protocol::Outcome;
use skorupa_protocol::password::Password;

use super::{ask_pwcheck, verdict_outcome};
use crate::pam::WorkerOutcome;

const SECRET: &[u8] = b"synthetic\xff";
const FRAME: &[u8] = b"\x0c\0\0\0\x01\x03synthetic\xff";

/// A fake worker: reads the whole request, checks it, then sends `reply`.
fn exchange(reply: &'static [u8], hold_open: bool) -> Option<WorkerOutcome> {
    timed_exchange(reply, hold_open).0
}

fn timed_exchange(reply: &'static [u8], hold_open: bool) -> (Option<WorkerOutcome>, Duration) {
    let (authd, mut worker) = UnixStream::pair().unwrap();
    let fake = thread::spawn(move || {
        let mut request = Vec::new();
        worker.read_to_end(&mut request).unwrap();
        assert_eq!(request, FRAME);
        worker.write_all(reply).unwrap();
        if hold_open {
            thread::sleep(Duration::from_millis(300));
        }
    });
    let started = Instant::now();
    let outcome = ask_pwcheck(
        authd,
        &Password::new(SECRET).unwrap(),
        started + Duration::from_millis(100),
    );
    let elapsed = started.elapsed();
    fake.join().unwrap();
    (outcome, elapsed)
}

#[test]
fn req_auth_007_sends_one_frame_and_reads_one_byte() {
    assert_eq!(exchange(b"\0", false), Some(WorkerOutcome::Accepted));
    assert_eq!(exchange(b"\x01", false), Some(WorkerOutcome::Denied));
    assert_eq!(exchange(b"\x02", false), Some(WorkerOutcome::Unavailable));
}

#[test]
fn req_auth_003_missing_extra_unknown_or_late_replies_are_no_result() {
    for reply in [&b""[..], b"\0\0", b"\x03", b"\xff"] {
        assert_eq!(exchange(reply, false), None, "{reply:?}");
    }
    // A worker that never closes must not hold the broker past its deadline.
    let (outcome, elapsed) = timed_exchange(b"\0", true);
    assert_eq!(outcome, None);
    assert!(elapsed < Duration::from_millis(300), "{elapsed:?}");
}

#[test]
fn req_auth_003_only_acceptance_grants() {
    assert_eq!(
        verdict_outcome(Some(WorkerOutcome::Accepted)),
        Outcome::Granted
    );
    for reply in [
        Some(WorkerOutcome::Denied),
        Some(WorkerOutcome::Unavailable),
        None,
    ] {
        assert_eq!(verdict_outcome(reply), Outcome::Denied);
    }
}

mod judging {
    use std::cell::Cell;
    use std::io::{Read, Write};
    use std::net::Shutdown;
    use std::os::unix::net::UnixStream;
    use std::thread;
    use std::time::{Duration, Instant};

    use skorupa_protocol::{
        Attempt, Challenge, CompositorInstance, LockEpoch, Outcome, SessionId, Verdict,
    };

    use super::FRAME;
    use crate::authd::{Challenges, judge};

    fn challenge(attempt: u32) -> Challenge {
        Challenge {
            compositor_instance: CompositorInstance([7; 16]),
            session: SessionId::new(b"c2").unwrap(),
            epoch: LockEpoch(4),
            attempt: Attempt(attempt),
        }
    }

    fn credential(bytes: &[u8]) -> UnixStream {
        let (mut ui, authd) = UnixStream::pair().unwrap();
        ui.write_all(bytes).unwrap();
        ui.shutdown(Shutdown::Write).unwrap();
        authd
    }

    /// One judgement against a fake worker; also reports whether it was asked.
    fn run(challenges: &mut Challenges, reply: &'static [u8]) -> (Option<Verdict>, bool) {
        let (authd, mut worker) = UnixStream::pair().unwrap();
        let fake = thread::spawn(move || {
            let mut request = Vec::new();
            worker.read_to_end(&mut request).unwrap();
            // Unasked, the peer is already gone.
            let _ = worker.write_all(reply);
            request
        });
        let asked = Cell::new(false);
        let mut authd = Some(authd);
        let verdict = judge(
            challenges,
            || {
                asked.set(true);
                Ok(authd.take().unwrap())
            },
            Instant::now() + Duration::from_secs(2),
        );
        drop(authd);
        let forwarded = fake.join().unwrap();
        if asked.get() {
            assert_eq!(forwarded, FRAME);
        }
        (verdict, asked.get())
    }

    #[test]
    fn req_auth_018_one_credential_one_check_one_verdict() {
        let mut challenges = Challenges::default();
        assert_eq!(run(&mut challenges, b"\0"), (None, false));
        assert!(challenges.admit(challenge(2), credential(FRAME)));
        let granted = challenge(2).verdict(Outcome::Granted);
        assert_eq!(run(&mut challenges, b"\0"), (Some(granted), true));
        assert_eq!(run(&mut challenges, b"\0"), (None, false));
    }

    #[test]
    fn req_auth_018_a_superseded_channel_is_never_read() {
        let mut challenges = Challenges::default();
        assert!(challenges.admit(challenge(2), credential(FRAME)));
        assert!(challenges.admit(challenge(3), credential(b"")));
        let denied = challenge(3).verdict(Outcome::Denied);
        assert_eq!(run(&mut challenges, b"\0"), (Some(denied), false));
    }

    #[test]
    fn req_auth_003_bad_credentials_and_worker_results_deny() {
        for (request, reply, asked) in [
            (FRAME, &b"\x01"[..], true),
            (FRAME, b"\x02", true),
            (FRAME, b"", true),
            (&FRAME[..FRAME.len() - 1], b"\0", false),
            (b"", b"\0", false),
        ] {
            let mut challenges = Challenges::default();
            assert!(challenges.admit(challenge(2), credential(request)));
            let reply: &'static [u8] = reply;
            let denied = challenge(2).verdict(Outcome::Denied);
            assert_eq!(run(&mut challenges, reply), (Some(denied), asked));
        }
    }
}

#[test]
fn req_auth_003_connect_returns_by_the_deadline_on_a_full_backlog() {
    use rustix::net::{AddressFamily, SocketAddrUnix, SocketType, bind, listen, socket};

    let path = std::env::temp_dir().join(format!("skorupa-pwcheck-{}.sock", std::process::id()));
    let _ = std::fs::remove_file(&path);
    let listener = socket(AddressFamily::UNIX, SocketType::STREAM, None).unwrap();
    bind(&listener, &SocketAddrUnix::new(&path).unwrap()).unwrap();
    // A backlog of 0 admits one pending peer; the next connect must wait.
    listen(&listener, 0).unwrap();
    let deadline = || Instant::now() + Duration::from_millis(50);
    let first = super::connect_pwcheck(&path, deadline());
    // Without the bound the second connect never returns; the watchdog
    // turns that into a failure instead of a hang.
    let (done, waited) = std::sync::mpsc::channel();
    let target = path.clone();
    thread::spawn(move || {
        let _ = done.send(super::connect_pwcheck(&target, deadline()).map(drop));
    });
    let second = waited.recv_timeout(Duration::from_millis(300));
    let late = super::connect_pwcheck(&path, Instant::now());
    std::fs::remove_file(&path).unwrap();
    assert!(first.is_ok());
    let second = second.expect("connect outlived its deadline");
    assert_eq!(second.unwrap_err().kind(), std::io::ErrorKind::WouldBlock);
    assert_eq!(late.unwrap_err().kind(), std::io::ErrorKind::TimedOut);
}
