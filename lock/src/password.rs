//! Scoped password I/O in an owned scratch buffer. Keep this in lock processes.

use std::fmt;
use std::io::{self, Read, Write};

use skorupa_protocol::PREFIX_LEN;
use skorupa_protocol::password::{self, MAX_FRAME_LEN, Password};
use zeroize::Zeroize;

/// Scratch storage for one password frame at a time. The entire buffer is
/// wiped after each operation, including error returns and unwinding panics.
/// This does not wipe caller-owned input, transport or foreign-library buffers.
pub struct PasswordBuffer([u8; MAX_FRAME_LEN]);

impl Default for PasswordBuffer {
    fn default() -> Self {
        Self([0; MAX_FRAME_LEN])
    }
}

struct Wipe<'a>(&'a mut [u8; MAX_FRAME_LEN]);

impl Drop for Wipe<'_> {
    fn drop(&mut self) {
        self.0.zeroize();
    }
}

impl PasswordBuffer {
    /// Reads one bounded frame and calls `consume` with a borrowing view.
    /// The caller owns the transport deadline and must not reuse a failed
    /// one-shot channel. This reads no bytes past the declared frame; it
    /// does not enforce one credential per connection or decide who may read.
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
    /// or incomplete read. Neither calls `consume`.
    pub fn read_with<T>(
        &mut self,
        source: &mut impl Read,
        consume: impl FnOnce(Password<'_>) -> T,
    ) -> Result<T, PasswordIoError> {
        let guard = Wipe(&mut self.0);
        let (prefix, rest) = guard
            .0
            .split_first_chunk_mut::<PREFIX_LEN>()
            .ok_or(password::Error::Truncated { needed: PREFIX_LEN })?;
        source.read_exact(prefix)?;
        let length = password::frame_len(*prefix)?;
        source.read_exact(&mut rest[..length - PREFIX_LEN])?;
        let password = password::decode(&guard.0[..length])?;
        Ok(consume(password))
    }

    /// Encodes and writes one frame. The caller owns the transport deadline
    /// and must close the channel on failure because a write may be partial.
    ///
    /// # Errors
    ///
    /// Returns an error if the frame could not be written in full.
    pub fn write_to(
        &mut self,
        destination: &mut impl Write,
        password: &Password<'_>,
    ) -> Result<(), PasswordIoError> {
        let guard = Wipe(&mut self.0);
        let length = password.encode(guard.0)?;
        destination.write_all(&guard.0[..length])?;
        Ok(())
    }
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
mod tests;
