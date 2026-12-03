//! The descriptor store protocol over a socket pair.

use std::io::IoSliceMut;
use std::mem::MaybeUninit;
use std::os::fd::AsFd;
use std::os::linux::net::SocketAddrExt;
use std::os::unix::net::{SocketAddr, UnixDatagram};

use rustix::net::{RecvAncillaryBuffer, RecvAncillaryMessage, RecvFlags, recvmsg};
use skorupa_bridge::notify::{STORE_NAME, connect, handed_back, remove, store};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

fn receive(socket: &UnixDatagram) -> Result<(String, usize)> {
    let mut text = [0; 128];
    let mut space = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(1))];
    let mut control = RecvAncillaryBuffer::new(&mut space);
    let got = recvmsg(
        socket,
        &mut [IoSliceMut::new(&mut text)],
        &mut control,
        RecvFlags::DONTWAIT,
    )?;
    let fds = control
        .drain()
        .filter(|message| matches!(message, RecvAncillaryMessage::ScmRights(_)))
        .count();
    let text = text.get(..got.bytes).ok_or("short")?;
    Ok((String::from_utf8(text.to_vec())?, fds))
}

/// REQ-LOCK-027: storing sends the inhibitor with its name and nothing else, so
/// no moment exists with the old one removed and the new one not yet kept;
/// removing sends no descriptor.
#[test]
fn req_lock_027_the_inhibitor_is_stored_under_its_name_in_one_message() -> Result<()> {
    let (manager, bridge) = UnixDatagram::pair()?;
    let (inhibitor, _peer) = UnixDatagram::pair()?;
    store(&bridge, inhibitor.as_fd())?;
    let name = "FDNAME=skorupa-bridge-inhibitor\n";
    assert_eq!(
        receive(&manager)?,
        (format!("FDSTORE=1\n{name}FDPOLL=0\n"), 1)
    );
    assert!(receive(&manager).is_err(), "nothing else was sent");
    remove(&bridge)?;
    assert_eq!(receive(&manager)?, (format!("FDSTOREREMOVE=1\n{name}"), 0));
    Ok(())
}

#[test]
fn req_lock_027_the_notify_socket_is_reached_by_path_or_abstract_name() -> Result<()> {
    let dir = std::env::temp_dir().join(format!("skorupa-notify-path-{}", std::process::id()));
    // Exclusive: a leftover directory fails the test instead of being reused.
    std::fs::create_dir(&dir)?;
    let path = dir.join("notify");
    let manager = UnixDatagram::bind(&path)?;
    remove(&connect(path.as_os_str())?)?;
    assert_eq!(receive(&manager)?.1, 0);
    std::fs::remove_dir_all(&dir)?;
    Ok(())
}

#[test]
fn req_lock_027_an_abstract_notify_socket_receives_the_message() -> Result<()> {
    let name = format!("skorupa-notify-abstract-{}", std::process::id());
    let manager = UnixDatagram::bind_addr(&SocketAddr::from_abstract_name(&name)?)?;
    remove(&connect(format!("@{name}").as_ref())?)?;
    assert_eq!(receive(&manager)?.1, 0);
    assert!(connect("@skorupa-no-such-notify-socket".as_ref()).is_err());
    Ok(())
}

/// REQ-LOCK-027: a manager that does not read its socket cannot hold the bridge
/// for ever; the send fails after the write timeout.
#[test]
fn req_lock_027_a_full_notify_queue_fails_the_send_instead_of_blocking() -> Result<()> {
    let dir = std::env::temp_dir().join(format!("skorupa-notify-full-{}", std::process::id()));
    std::fs::create_dir(&dir)?;
    let path = dir.join("notify");
    let _manager = UnixDatagram::bind(&path)?;
    let bridge = connect(path.as_os_str())?;
    let error = (0..100_000)
        .find_map(|_| remove(&bridge).err())
        .ok_or("the queue never filled")?;
    assert!(matches!(
        error.kind(),
        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
    ));
    std::fs::remove_dir_all(&dir)?;
    Ok(())
}

/// REQ-LOCK-027: a restarted bridge counts the inhibitor as held only when the
/// manager handed back a descriptor of that name to this very process.
#[test]
fn req_lock_027_the_stored_inhibitor_is_adopted_only_when_handed_to_this_process() {
    let (pid, fds) = (42, Some("2"));
    let names = format!("other:{STORE_NAME}");
    assert!(handed_back(pid, Some("42"), fds, Some(&names)));
    assert!(
        !handed_back(pid, Some("43"), fds, Some(&names)),
        "stale pid"
    );
    assert!(!handed_back(pid, None, fds, Some(&names)));
    assert!(
        !handed_back(pid, Some("42"), Some("1"), Some(&names)),
        "name beyond the count"
    );
    assert!(!handed_back(pid, Some("42"), fds, Some("other:another")));
    assert!(!handed_back(pid, Some("42"), Some("x"), Some(&names)));
    assert!(!handed_back(pid, Some("42"), fds, None));
}
