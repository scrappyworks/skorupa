//! The compositor channel over in-memory streams.

use std::io::{self, Cursor, ErrorKind, Read};

use std::io::Write;
use std::os::unix::net::UnixStream;
use std::time::Duration;

use skorupa_bridge::channel::{read_order, receive_order, send_report, write_report};
use skorupa_protocol::LockEpoch;
use skorupa_protocol::bridge::{MAX_FRAME_LEN, Order, Report};

/// A stream that hands out one byte per read, as a slow peer would.
struct Trickle<'a>(&'a [u8]);

impl Read for Trickle<'_> {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        let (Some((first, rest)), Some(slot)) = (self.0.split_first(), out.first_mut()) else {
            return Ok(0);
        };
        *slot = *first;
        self.0 = rest;
        Ok(1)
    }
}

macro_rules! frame {
    ($order:expr) => {{
        let mut out = [0; MAX_FRAME_LEN];
        let n = $order.encode(&mut out).unwrap();
        out[..n].to_vec()
    }};
}

#[test]
fn req_proto_011_an_order_split_over_many_reads_is_one_order() {
    let order = Order::LockAcknowledged {
        epoch: LockEpoch(7),
    };
    assert_eq!(read_order(&mut Trickle(&frame!(order))).unwrap(), order);
}

#[test]
fn req_proto_009_an_oversized_prefix_is_refused_before_the_body_is_read() {
    let mut stream = Cursor::new([65, 0, 0, 0, 1, 32, 0, 0]);
    let error = read_order(&mut stream).unwrap_err();
    assert_eq!(error.kind(), ErrorKind::InvalidData);
    assert_eq!(stream.position(), 4);
}

#[test]
fn req_proto_002_a_closed_stream_and_a_foreign_frame_are_errors() {
    let bytes = frame!(Order::LockAcknowledged {
        epoch: LockEpoch(7),
    });
    let cut = read_order(&mut Cursor::new(&bytes[..bytes.len() - 1])).unwrap_err();
    assert_eq!(cut.kind(), ErrorKind::UnexpectedEof);
    let mut report = Vec::new();
    write_report(&mut report, Report::LogindUnlock).unwrap();
    let foreign = read_order(&mut Cursor::new(report)).unwrap_err();
    assert_eq!(foreign.kind(), ErrorKind::InvalidData);
}

#[test]
fn req_proto_007_a_report_is_written_as_one_frame() {
    let mut out = Vec::new();
    write_report(&mut out, Report::PrepareForSleep { nonce: 3 }).unwrap();
    assert_eq!(out, b"\x0a\0\0\0\x01\x11\x03\0\0\0\0\0\0\0");
}

/// A peer that stops in the middle of a frame is cut off after the limit, and
/// one that sends nothing is waited for.
#[test]
fn req_proto_002_a_stalled_frame_times_out() {
    let (bridge, mut compositor) = UnixStream::pair().unwrap();
    let frame = frame!(Order::LockAcknowledged {
        epoch: LockEpoch(7),
    });
    compositor.write_all(&frame[..2]).unwrap();
    let error = receive_order(&bridge, Duration::from_millis(100)).unwrap_err();
    assert_eq!(error.kind(), ErrorKind::TimedOut);
    // A whole frame is read as before.
    let (bridge, mut compositor) = UnixStream::pair().unwrap();
    compositor.write_all(&frame).unwrap();
    assert!(receive_order(&bridge, Duration::from_millis(100)).is_ok());
}

/// A compositor that never reads cannot hold up a report for ever.
#[test]
fn req_proto_002_a_report_to_a_full_stream_times_out() {
    let (bridge, _compositor) = UnixStream::pair().unwrap();
    let limit = Duration::from_millis(50);
    let error = (0..1_000_000)
        .find_map(|_| send_report(&bridge, Report::LogindUnlock, limit).err())
        .expect("the stream fills up");
    assert_eq!(error.kind(), ErrorKind::TimedOut);
}
