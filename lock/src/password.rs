//! Scoped password I/O in an owned scratch buffer. Keep this in lock processes.

use std::fmt;
use std::io::{self, Read, Write};
use std::os::unix::net::UnixStream;
use std::time::Instant;

use skorupa_protocol::PREFIX_LEN;
use skorupa_protocol::password::{self, MAX_FRAME_LEN, Password};
use zeroize::{Zeroize, Zeroizing};

mod deadline;
use deadline::DeadlineRead;

/// Scratch storage for one password frame at a time. The entire buffer is
/// wiped after each operation, including error returns and unwinding panics.
/// This does not wipe caller-owned input, transport or foreign-library buffers.
pub struct PasswordBuffer([u8; MAX_FRAME_LEN]);

impl Default for PasswordBuffer {
    fn default() -> Self {
        Self([0; MAX_FRAME_LEN])
    }
}

/// Wipes the borrowed array on drop, including during unwinding.
pub(crate) struct Wipe<'a, const N: usize>(pub(crate) &'a mut [u8; N]);

impl<const N: usize> Drop for Wipe<'_, N> {
    fn drop(&mut self) {
        self.0.zeroize();
    }
}

// Each successful call advances by at least one byte. In particular, do not
// retry Interrupted indefinitely with a partially filled secret buffer.
fn read_exact_no_retry(source: &mut impl Read, mut out: &mut [u8]) -> io::Result<()> {
    while !out.is_empty() {
        let count = source.read(out)?;
        if count == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        out = out.get_mut(count..).ok_or(io::ErrorKind::InvalidData)?;
    }
    Ok(())
}

fn write_all_no_retry(destination: &mut impl Write, mut data: &[u8]) -> io::Result<()> {
    while !data.is_empty() {
        let count = destination.write(data)?;
        if count == 0 {
            return Err(io::ErrorKind::WriteZero.into());
        }
        data = data.get(count..).ok_or(io::ErrorKind::InvalidData)?;
    }
    Ok(())
}

impl PasswordBuffer {
    /// Reads one bounded frame and calls `consume` with a borrowing view.
    /// The caller owns the transport deadline and must not reuse a failed
    /// one-shot channel. This consumes one frame from `source`; a buffered
    /// reader can read ahead on the transport and retain secret bytes. Use
    /// unbuffered I/O for password channels. This checks neither channel
    /// authority nor end of request (EOF).
    ///
    /// The password view cannot leave the callback:
    ///
    /// ```compile_fail
    /// use skorupa_lock::password::PasswordBuffer;
    /// let mut buffer = PasswordBuffer::default();
    /// let mut source: &[u8] = &[];
    /// let outside = buffer.read_with(&mut source, |password| password);
    /// ```
    ///
    /// # Errors
    ///
    /// Returns a wire error for malformed input, or an I/O error for a failed
    /// or incomplete read. This does not retry `Interrupted`. Neither error
    /// calls `consume`.
    pub fn read_with<T>(
        &mut self,
        source: &mut impl Read,
        consume: impl FnOnce(Password<'_>) -> T,
    ) -> Result<T, PasswordIoError> {
        let guard = Wipe(&mut self.0);
        Ok(consume(read_frame(guard.0, source)?))
    }

    /// Consumes a single password request only after the sender closes its
    /// write side. Use a channel with an absolute deadline covering the entire
    /// exchange, including this EOF check. A zero-byte read into a nonempty
    /// buffer must mean terminal EOF. Do not reuse the channel.
    ///
    /// # Errors
    ///
    /// Rejects malformed or incomplete frames, trailing bytes and all I/O
    /// errors without calling `consume`. Does not retry `Interrupted`.
    pub fn read_request_with<T>(
        &mut self,
        source: &mut impl Read,
        consume: impl FnOnce(Password<'_>) -> T,
    ) -> Result<T, PasswordIoError> {
        let guard = Wipe(&mut self.0);
        read_request(guard.0, source, consume)
    }

    /// Reads a one-shot request before `deadline`, without changing socket
    /// settings. The prefix, body and EOF share one absolute kernel timer.
    /// The caller must be the exclusive reader and retire the channel after
    /// the request. The deadline covers reading, not the `consume` callback.
    ///
    /// # Errors
    ///
    /// Returns a frame or I/O error without calling `consume`. A socket read
    /// timeout is reported as [`io::ErrorKind::TimedOut`].
    pub fn read_socket_request_with<T>(
        &mut self,
        source: &UnixStream,
        deadline: Instant,
        consume: impl FnOnce(Password<'_>) -> T,
    ) -> Result<T, PasswordIoError> {
        let guard = Wipe(&mut self.0);
        read_request(guard.0, &mut DeadlineRead::new(source, deadline)?, consume)
    }

    /// Encodes and writes one frame. The caller owns the transport deadline
    /// and must close the channel on failure because a write may be partial.
    /// Success means `destination` accepted all bytes; this does not flush
    /// a buffered writer. Use unbuffered I/O on password channels.
    ///
    /// # Errors
    ///
    /// Returns an error if the frame could not be written in full. This does
    /// not retry `Interrupted`.
    pub fn write_to(
        &mut self,
        destination: &mut impl Write,
        password: &Password<'_>,
    ) -> Result<(), PasswordIoError> {
        let guard = Wipe(&mut self.0);
        let length = password.encode(guard.0)?;
        write_all_no_retry(destination, &guard.0[..length])?;
        Ok(())
    }
}

fn read_request<T>(
    bytes: &mut [u8; MAX_FRAME_LEN],
    source: &mut impl Read,
    consume: impl FnOnce(Password<'_>) -> T,
) -> Result<T, PasswordIoError> {
    let password = read_frame(bytes, source)?;
    // Extra data can itself contain secret bytes, even on a bad request.
    let mut extra = Zeroizing::new([0]);
    if source.read(&mut *extra)? != 0 {
        return Err(password::Error::TrailingBytes.into());
    }
    Ok(consume(password))
}

fn read_frame<'a>(
    bytes: &'a mut [u8; MAX_FRAME_LEN],
    source: &mut impl Read,
) -> Result<Password<'a>, PasswordIoError> {
    let (prefix, rest) = bytes
        .split_first_chunk_mut::<PREFIX_LEN>()
        .ok_or(password::Error::Truncated { needed: PREFIX_LEN })?;
    read_exact_no_retry(source, prefix)?;
    let length = password::frame_len(*prefix)?;
    read_exact_no_retry(source, &mut rest[..length - PREFIX_LEN])?;
    Ok(password::decode(&bytes[..length])?)
}

/// Secret-free failure information; even arbitrary I/O error payloads are discarded.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PasswordIoError {
    /// The kind of a failed I/O operation.
    Io(io::ErrorKind),
    /// The password frame failed a codec check.
    Wire(password::Error),
}

impl From<io::Error> for PasswordIoError {
    fn from(error: io::Error) -> Self {
        Self::Io(error.kind())
    }
}

impl From<password::Error> for PasswordIoError {
    fn from(error: password::Error) -> Self {
        Self::Wire(error)
    }
}

impl fmt::Display for PasswordIoError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(kind) => write!(f, "password frame I/O: {kind:?}"),
            Self::Wire(error) => error.fmt(f),
        }
    }
}

impl std::error::Error for PasswordIoError {}

#[cfg(test)]
#[path = "password_tests.rs"]
pub(crate) mod tests;
