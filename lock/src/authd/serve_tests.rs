use std::io::{self, IoSlice, Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::os::fd::{AsFd, OwnedFd};
use std::os::unix::net::{UnixDatagram, UnixStream};
use std::thread;
use std::time::Duration;

use rustix::net::{
    AddressFamily, SendAncillaryBuffer, SendAncillaryMessage, SendFlags, SocketAddrUnix,
    SocketFlags, SocketType, bind, listen, sendmsg, socket_with,
};
use skorupa_protocol::{
    Attempt, Challenge, CompositorInstance, LockEpoch, MAX_FRAME_LEN, Message, Outcome, SessionId,
    decode,
};

use super::{ServeError, adopt, receive_challenge, serve};

const GOOD: &[u8] = b"\x0c\0\0\0\x01\x03synthetic\xff";

const LIMIT: Duration = Duration::from_millis(200);
/// For tests whose whole frame is already queued.
const GENEROUS: Duration = Duration::from_secs(5);

fn challenge(attempt: u32) -> Challenge {
    Challenge {
        compositor_instance: CompositorInstance([7; 16]),
        session: SessionId::new(b"c2").unwrap(),
        epoch: LockEpoch(4),
        attempt: Attempt(attempt),
    }
}

/// A credential channel that already holds `frame` and EOF.
fn credential(frame: &[u8]) -> OwnedFd {
    let (mut ui, authd) = UnixStream::pair().unwrap();
    ui.write_all(frame).unwrap();
    ui.shutdown(Shutdown::Write).unwrap();
    authd.into()
}

fn send(compositor: &UnixStream, challenge: Challenge, fds: &[OwnedFd]) {
    let mut bytes = [0; MAX_FRAME_LEN];
    let len = Message::Challenge(challenge).encode(&mut bytes).unwrap();
    send_part(compositor, &bytes[..len], fds);
}

fn send_part(compositor: &UnixStream, bytes: &[u8], fds: &[OwnedFd]) {
    let borrowed: Vec<_> = fds.iter().map(AsFd::as_fd).collect();
    let mut space = [std::mem::MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(2))];
    let mut control = SendAncillaryBuffer::new(&mut space);
    if !borrowed.is_empty() {
        assert!(control.push(SendAncillaryMessage::ScmRights(&borrowed)));
    }
    let slices = [IoSlice::new(bytes)];
    sendmsg(compositor, &slices, &mut control, SendFlags::empty()).unwrap();
}

#[test]
fn req_auth_018_each_challenge_comes_with_its_own_channel() {
    let (compositor, authd) = UnixStream::pair().unwrap();
    send(&compositor, challenge(1), &[credential(b"one")]);
    send(&compositor, challenge(2), &[credential(b"two")]);
    for (attempt, expected) in [(1, "one"), (2, "two")] {
        let (held, mut channel) = receive_challenge(&authd, GENEROUS).unwrap().unwrap();
        let mut text = String::new();
        channel.read_to_string(&mut text).unwrap();
        assert_eq!((held, text.as_str()), (challenge(attempt), expected));
    }
    drop(compositor);
    assert!(receive_challenge(&authd, GENEROUS).unwrap().is_none());
}

#[test]
fn req_auth_020_any_other_descriptor_or_channel_is_refused() {
    let datagram = OwnedFd::from(UnixDatagram::pair().unwrap().0);
    for fds in [
        vec![],
        vec![credential(b""), credential(b"")],
        vec![datagram],
    ] {
        let (compositor, authd) = UnixStream::pair().unwrap();
        send(&compositor, challenge(1), &fds);
        let result = receive_challenge(&authd, GENEROUS);
        assert!(
            matches!(result, Err(ServeError::Descriptors)),
            "{}",
            fds.len()
        );
    }
}

#[test]
fn req_auth_020_a_descriptor_in_a_later_part_of_the_frame_counts() {
    let (compositor, authd) = UnixStream::pair().unwrap();
    let mut bytes = [0; MAX_FRAME_LEN];
    let len = Message::Challenge(challenge(1)).encode(&mut bytes).unwrap();
    send_part(&compositor, &bytes[..4], &[credential(b"")]);
    let reader = thread::spawn(move || receive_challenge(&authd, Duration::from_secs(5)));
    thread::sleep(Duration::from_millis(50));
    send_part(&compositor, &bytes[4..len], &[credential(b"")]);
    assert!(matches!(
        reader.join().unwrap(),
        Err(ServeError::Descriptors)
    ));
}

#[test]
fn req_auth_002_a_verdict_is_not_a_challenge() {
    let (compositor, authd) = UnixStream::pair().unwrap();
    let verdict = Message::Verdict(challenge(1).verdict(Outcome::Granted));
    let mut bytes = [0; MAX_FRAME_LEN];
    let len = verdict.encode(&mut bytes).unwrap();
    // A valid credential channel comes with it: the kind alone is refused.
    send_part(&compositor, &bytes[..len], &[credential(b"")]);
    let result = receive_challenge(&authd, LIMIT);
    assert!(matches!(result, Err(ServeError::Protocol)));
}

#[test]
fn req_auth_020_only_a_connected_unix_stream_is_adopted() {
    let (connected, _peer) = UnixStream::pair().unwrap();
    assert!(adopt(connected.into()).is_ok());
    let (datagram, _peer) = UnixDatagram::pair().unwrap();
    assert!(adopt(datagram.into()).is_err());
    // Binding the unnamed address makes Linux pick a unique abstract name.
    let listener = socket_with(
        AddressFamily::UNIX,
        SocketType::STREAM,
        SocketFlags::CLOEXEC,
        None,
    )
    .unwrap();
    bind(&listener, &SocketAddrUnix::new_unnamed()).unwrap();
    listen(&listener, 1).unwrap();
    assert!(adopt(listener).is_err());
    let (pipe, _write) = std::io::pipe().unwrap();
    assert!(adopt(pipe.into()).is_err());
}

#[test]
fn req_auth_020_an_unconnected_or_foreign_stream_is_refused() {
    let flags = SocketFlags::CLOEXEC;
    let unconnected = socket_with(AddressFamily::UNIX, SocketType::STREAM, flags, None).unwrap();
    assert!(adopt(unconnected).is_err());
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let tcp = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
    assert!(adopt(OwnedFd::from(tcp)).is_err());
}

/// `receive_challenge` after `bytes` of a frame, bounded so that a missing
/// deadline fails the test instead of hanging it.
fn stalled(bytes: &[u8], limit: Duration) -> Result<(), ServeError> {
    let (mut compositor, authd) = UnixStream::pair().unwrap();
    compositor.write_all(bytes).unwrap();
    let (done, result) = std::sync::mpsc::channel();
    thread::spawn(move || done.send(receive_challenge(&authd, limit).map(|_| ())));
    let result = result.recv_timeout(Duration::from_secs(5)).unwrap();
    drop(compositor);
    result
}

#[test]
fn req_auth_020_a_stalled_frame_ends_by_its_deadline() {
    let started = std::time::Instant::now();
    assert!(
        matches!(stalled(&[9, 0], LIMIT), Err(ServeError::Io(e)) if e.kind() == io::ErrorKind::TimedOut)
    );
    assert!(started.elapsed() < Duration::from_secs(2));
    // Limits that cannot be armed are refused, not waited on.
    for limit in [Duration::ZERO, Duration::MAX] {
        assert!(
            matches!(stalled(&[9], limit), Err(ServeError::Io(_))),
            "{limit:?}"
        );
    }
}

/// Runs `serve` against a fake `pwcheck` that accepts exactly `GOOD`.
fn run(script: impl FnOnce(&UnixStream)) -> (Result<(), ServeError>, Vec<Outcome>, usize) {
    let (compositor, authd) = UnixStream::pair().unwrap();
    let server = thread::spawn(move || {
        let mut asked = 0;
        let result = serve(
            &authd,
            |_| {
                asked += 1;
                let (client, mut worker) = UnixStream::pair()?;
                thread::spawn(move || {
                    let mut request = Vec::new();
                    worker.read_to_end(&mut request).unwrap();
                    worker
                        .write_all(if request == GOOD { b"\0" } else { b"\x01" })
                        .unwrap();
                });
                Ok(client)
            },
            Duration::from_secs(5),
        );
        (result, asked)
    });
    script(&compositor);
    let _ = compositor.shutdown(Shutdown::Write);
    let (result, asked) = server.join().unwrap();
    let mut replies = Vec::new();
    let _ = (&compositor).read_to_end(&mut replies);
    let mut outcomes = Vec::new();
    while !replies.is_empty() {
        let (Message::Verdict(verdict), used) = decode(&replies).unwrap() else {
            panic!("authd sent something but a verdict");
        };
        assert_eq!(
            verdict.compositor_instance,
            challenge(0).compositor_instance
        );
        outcomes.push(verdict.outcome);
        replies.drain(..used);
    }
    (result, outcomes, asked)
}

#[test]
fn req_auth_018_each_challenge_is_judged_from_its_own_channel() {
    let (result, outcomes, asked) = run(|compositor| {
        send(
            compositor,
            challenge(1),
            &[credential(b"\x0c\0\0\0\x01\x03synthetic\xfe")],
        );
        send(compositor, challenge(2), &[credential(GOOD)]);
    });
    assert!(result.is_ok());
    assert_eq!(outcomes, [Outcome::Denied, Outcome::Granted]);
    assert_eq!(asked, 2);
}

#[test]
fn req_auth_019_a_replayed_challenge_is_not_judged_again() {
    let (result, outcomes, asked) = run(|compositor| {
        send(compositor, challenge(1), &[credential(GOOD)]);
        send(compositor, challenge(1), &[credential(GOOD)]);
    });
    assert!(result.is_ok());
    assert_eq!((outcomes, asked), (vec![Outcome::Granted], 1));
}

#[test]
fn req_auth_020_an_idle_inherited_connection_is_waited_on() {
    let (compositor, authd) = UnixStream::pair().unwrap();
    authd.set_nonblocking(true).unwrap();
    authd
        .set_read_timeout(Some(Duration::from_millis(50)))
        .unwrap();
    let server = thread::spawn(move || serve(&authd, |_| unreachable!(), Duration::from_secs(1)));
    thread::sleep(Duration::from_millis(100));
    drop(compositor);
    assert!(server.join().unwrap().is_ok());
}
