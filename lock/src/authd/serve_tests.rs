use std::io::{IoSlice, Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::os::fd::{AsFd, OwnedFd};
use std::os::linux::net::SocketAddrExt;
use std::os::unix::net::{SocketAddr, UnixDatagram, UnixListener, UnixStream};
use std::thread;
use std::time::Duration;

use rustix::net::{
    AddressFamily, SendAncillaryBuffer, SendAncillaryMessage, SendFlags, SocketFlags, SocketType,
    sendmsg, socket_with,
};
use skorupa_protocol::{
    Attempt, Challenge, CompositorInstance, LockEpoch, MAX_FRAME_LEN, Message, SessionId,
};

use super::{ServeError, adopt, receive_challenge};

const LIMIT: Duration = Duration::from_millis(200);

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
        let (held, mut channel) = receive_challenge(&authd, LIMIT).unwrap().unwrap();
        let mut text = String::new();
        channel.read_to_string(&mut text).unwrap();
        assert_eq!((held, text.as_str()), (challenge(attempt), expected));
    }
    drop(compositor);
    assert!(receive_challenge(&authd, LIMIT).unwrap().is_none());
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
        let result = receive_challenge(&authd, LIMIT);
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
fn req_auth_020_only_a_connected_unix_stream_is_adopted() {
    let (connected, _peer) = UnixStream::pair().unwrap();
    assert!(adopt(connected.into()).is_ok());
    let (datagram, _peer) = UnixDatagram::pair().unwrap();
    assert!(adopt(datagram.into()).is_err());
    // An abstract name keeps the test off the file system; time and PID make it unique.
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
    let name = format!(
        "skorupa-adopt-{}-{}",
        std::process::id(),
        nanos.unwrap().as_nanos()
    );
    let listener = UnixListener::bind_addr(&SocketAddr::from_abstract_name(name).unwrap());
    assert!(adopt(listener.unwrap().into()).is_err());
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

#[test]
fn req_auth_020_a_stalled_frame_ends_by_its_deadline() {
    let (mut compositor, authd) = UnixStream::pair().unwrap();
    compositor.write_all(&[9, 0]).unwrap();
    let (done, result) = std::sync::mpsc::channel();
    thread::spawn(move || done.send(receive_challenge(&authd, LIMIT).map(|_| ())));
    // A regression leaves the reader blocked; the test fails instead of hanging.
    let result = result.recv_timeout(Duration::from_secs(5)).unwrap();
    assert!(matches!(result, Err(ServeError::Io(_))));
    let (mut peer, reader) = UnixStream::pair().unwrap();
    peer.write_all(&[9]).unwrap();
    assert!(receive_challenge(&reader, Duration::MAX).is_err());
}
