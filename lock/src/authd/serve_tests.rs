use std::net::{TcpListener, TcpStream};
use std::os::fd::OwnedFd;
use std::os::linux::net::SocketAddrExt;
use std::os::unix::net::{SocketAddr, UnixDatagram, UnixListener, UnixStream};

use rustix::net::{AddressFamily, SocketFlags, SocketType, socket_with};

use super::adopt;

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
