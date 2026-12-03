use std::net::{TcpListener, TcpStream};
use std::os::fd::OwnedFd;
use std::os::unix::net::{UnixDatagram, UnixStream};

use rustix::net::{
    AddressFamily, SocketAddrUnix, SocketFlags, SocketType, bind, listen, socket_with,
};

use super::adopt;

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
    let file = std::fs::File::open("/proc/self/exe").unwrap();
    assert!(adopt(OwnedFd::from(file)).is_err());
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
