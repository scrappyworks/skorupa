//! The descriptor store protocol over a socket pair.

use std::io::IoSliceMut;
use std::mem::MaybeUninit;
use std::os::fd::AsFd;
use std::os::unix::net::UnixDatagram;

use rustix::net::{RecvAncillaryBuffer, RecvAncillaryMessage, RecvFlags, recvmsg};
use skorupa_bridge::notify::{remove, store};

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
