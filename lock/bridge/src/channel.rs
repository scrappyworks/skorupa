//! The compositor channel: whole bridge frames over a byte stream.

use std::io::{self, Read, Write};
use std::os::unix::net::UnixStream;
use std::time::{Duration, Instant};

use skorupa_protocol::PREFIX_LEN;
use skorupa_protocol::bridge::{self, MAX_FRAME_LEN, Order, Report};

/// Reads the next order. The prefix is judged before the body is read, so a
/// peer cannot make the bridge buffer more than [`MAX_FRAME_LEN`] bytes.
///
/// # Errors
///
/// An `UnexpectedEof` error means the compositor closed the channel. Any
/// other error means a broken frame or stream; the bridge must close the
/// channel (REQ-PROTO-002).
pub fn read_order(stream: &mut impl Read) -> io::Result<Order> {
    let invalid =
        |error: bridge::Error| io::Error::new(io::ErrorKind::InvalidData, format!("{error:?}"));
    let mut frame = [0; MAX_FRAME_LEN];
    let (prefix, rest) = frame.split_at_mut(PREFIX_LEN);
    stream.read_exact(prefix)?;
    let len = bridge::frame_len(prefix.try_into().map_err(|_| io::ErrorKind::InvalidData)?)
        .map_err(invalid)?;
    stream.read_exact(
        rest.get_mut(..len - PREFIX_LEN)
            .ok_or(io::ErrorKind::InvalidData)?,
    )?;
    let (order, used) =
        Order::decode(frame.get(..len).ok_or(io::ErrorKind::InvalidData)?).map_err(invalid)?;
    debug_assert_eq!(used, len);
    Ok(order)
}

/// Writes one report as a single frame.
///
/// # Errors
///
/// Any error from the stream; the bridge must then close the channel.
pub fn write_report(stream: &mut impl Write, report: Report) -> io::Result<()> {
    let mut frame = [0; MAX_FRAME_LEN];
    let len = report
        .encode(&mut frame)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, format!("{error:?}")))?;
    stream.write_all(frame.get(..len).ok_or(io::ErrorKind::InvalidData)?)
}

/// How long the compositor has to finish a frame it began, and to take a report.
pub const FRAME_TIMEOUT: Duration = Duration::from_secs(2);

/// Reads from the stream with no limit until the first byte of a frame
/// arrives, then within one deadline for the whole frame.
struct FrameReader<'a> {
    stream: &'a UnixStream,
    limit: Duration,
    deadline: Option<Instant>,
}

impl Read for FrameReader<'_> {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        let remaining = match self.deadline {
            None => None,
            Some(deadline) => Some(
                deadline
                    .checked_duration_since(Instant::now())
                    .filter(|left| !left.is_zero())
                    .ok_or(io::ErrorKind::TimedOut)?,
            ),
        };
        self.stream.set_read_timeout(remaining)?;
        let n = match (&*self.stream).read(out) {
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                return Err(io::ErrorKind::TimedOut.into());
            }
            other => other?,
        };
        if n > 0 && self.deadline.is_none() {
            let deadline = Instant::now()
                .checked_add(self.limit)
                .ok_or(io::ErrorKind::InvalidInput)?;
            self.deadline = Some(deadline);
        }
        Ok(n)
    }
}

/// Waits for the next order without a limit, then requires the rest of its
/// frame within `limit`, so that a peer that stops mid-frame cannot hold the
/// bridge (REQ-PROTO-002).
///
/// # Errors
///
/// As [`read_order`]; `TimedOut` when the frame was not finished in time.
pub fn receive_order(stream: &UnixStream, limit: Duration) -> io::Result<Order> {
    read_order(&mut FrameReader {
        stream,
        limit,
        deadline: None,
    })
}

/// Writes one report, giving up after `limit` if the compositor does not read.
///
/// # Errors
///
/// As [`write_report`]; `TimedOut` when the stream stayed full.
pub fn send_report(stream: &UnixStream, report: Report, limit: Duration) -> io::Result<()> {
    stream.set_write_timeout(Some(limit))?;
    write_report(&mut &*stream, report).map_err(|error| match error.kind() {
        io::ErrorKind::WouldBlock => io::ErrorKind::TimedOut.into(),
        _ => error,
    })
}
