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
