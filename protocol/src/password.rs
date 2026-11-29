//! Password-only frames for private lock channels, not for the compositor.
//!
//! The common header (version 1, kind 3) is followed by the password bytes,
//! with no terminator or padding. The outer prefix counts the whole body.
//! Identity, attempt binding, I/O and wiping storage belong to `lock/`.

use core::fmt;

use crate::{HEADER_LEN, PREFIX_LEN, VERSION};

/// Largest password frame, including its prefix and header.
pub const MAX_FRAME_LEN: usize = 512;
/// Largest password accepted by this protocol, in bytes.
pub const MAX_PASSWORD_LEN: usize = MAX_FRAME_LEN - HEADER_LEN;
const KIND: u8 = 3;
const MAX_BODY: usize = MAX_FRAME_LEN - PREFIX_LEN;
const MIN_BODY: usize = HEADER_LEN - PREFIX_LEN + 1;

/// A nonempty borrowed password without NUL bytes, at most [`MAX_PASSWORD_LEN`].
/// The owner, not this view, must wipe the underlying storage after use.
pub struct Password<'a>(&'a [u8]);

impl<'a> Password<'a> {
    /// Validates bytes without copying or requiring UTF-8.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Empty`], [`Error::TooLong`] or [`Error::ContainsNul`].
    pub fn new(bytes: &'a [u8]) -> Result<Self, Error> {
        if bytes.is_empty() {
            return Err(Error::Empty);
        }
        if bytes.len() > MAX_PASSWORD_LEN {
            return Err(Error::TooLong);
        }
        if bytes.contains(&0) {
            return Err(Error::ContainsNul);
        }
        Ok(Self(bytes))
    }

    /// Borrows the secret for use by a lock component. Do not log the bytes.
    #[must_use]
    pub const fn as_bytes(&self) -> &'a [u8] {
        self.0
    }

    /// Writes one complete frame and returns its length. The caller must wipe
    /// `out` after using it. Bytes after the frame are untouched.
    ///
    /// # Errors
    ///
    /// Returns [`Error::BufferTooSmall`] without modifying `out` if it does not
    /// have space for the whole frame.
    pub fn encode(&self, out: &mut [u8]) -> Result<usize, Error> {
        let needed = HEADER_LEN.saturating_add(self.0.len());
        let too_small = Error::BufferTooSmall { needed };
        let (header, payload) = out
            .get_mut(..needed)
            .and_then(<[u8]>::split_first_chunk_mut::<HEADER_LEN>)
            .ok_or(too_small)?;
        let body = u32::try_from(needed.saturating_sub(PREFIX_LEN)).map_err(|_| Error::TooLong)?;
        let [a, b, c, d] = body.to_le_bytes();
        *header = [a, b, c, d, VERSION, KIND];
        payload.copy_from_slice(self.0);
        Ok(needed)
    }
}

impl fmt::Debug for Password<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Password([REDACTED])")
    }
}

/// Failures of the password codec. No variant carries untrusted bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    /// A password is required; an empty password is not sent to PAM.
    Empty,
    /// The length exceeds the password channel's limit.
    TooLong,
    /// A NUL would truncate the password at a C string boundary.
    ContainsNul,
    /// The version is not the shared protocol version.
    WrongVersion,
    /// The frame is not a password frame.
    WrongKind,
    /// A declared frame or its prefix does not fit in the input.
    Truncated {
        /// Bytes needed from the start of the frame.
        needed: usize,
    },
    /// Extra bytes follow the declared frame.
    TrailingBytes,
    /// An output buffer does not fit the entire frame.
    BufferTooSmall {
        /// Bytes needed from the start of the output.
        needed: usize,
    },
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Empty => f.write_str("missing password"),
            Self::TooLong => f.write_str("password frame exceeds its size limit"),
            Self::ContainsNul => f.write_str("password contains a NUL"),
            Self::WrongVersion => f.write_str("unsupported password frame version"),
            Self::WrongKind => f.write_str("not a password frame"),
            Self::Truncated { needed } => write!(f, "password frame needs {needed} input bytes"),
            Self::TrailingBytes => f.write_str("bytes after password frame"),
            Self::BufferTooSmall { needed } => {
                write!(f, "password frame needs {needed} output bytes")
            }
        }
    }
}

impl core::error::Error for Error {}

/// Checks the password frame size before any body bytes are read.
///
/// # Errors
///
/// Returns [`Error::Empty`] for a body too short to hold any password or
/// [`Error::TooLong`] if the total length exceeds [`MAX_FRAME_LEN`].
pub fn frame_len(prefix: [u8; PREFIX_LEN]) -> Result<usize, Error> {
    let body = usize::try_from(u32::from_le_bytes(prefix)).map_err(|_| Error::TooLong)?;
    match body {
        ..MIN_BODY => Err(Error::Empty),
        MIN_BODY..=MAX_BODY => Ok(body.saturating_add(PREFIX_LEN)),
        _ => Err(Error::TooLong),
    }
}

/// Decodes exactly one password frame as a view into `input`, without copying.
///
/// # Errors
///
/// Rejects invalid prefixes, versions, kinds or password bytes, and any input
/// that is shorter or longer than the declared frame.
pub fn decode(input: &[u8]) -> Result<Password<'_>, Error> {
    let (prefix, body) = input
        .split_first_chunk::<PREFIX_LEN>()
        .ok_or(Error::Truncated { needed: PREFIX_LEN })?;
    let needed = frame_len(*prefix)?;
    if input.len() < needed {
        return Err(Error::Truncated { needed });
    }
    if input.len() > needed {
        return Err(Error::TrailingBytes);
    }
    let ([version, kind], payload) = body.split_first_chunk::<2>().ok_or(Error::Empty)?;
    if *version != VERSION {
        return Err(Error::WrongVersion);
    }
    if *kind != KIND {
        return Err(Error::WrongKind);
    }
    Password::new(payload)
}

#[cfg(kani)]
mod proofs;
