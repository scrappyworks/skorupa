//! Frames between the compositor and `lock/bridge`, on a channel of their own.
//!
//! The header is the common one (version 1, then a kind). Report kinds start
//! at 16, so the control decoder refuses every bridge frame and none can be
//! read as a [`crate::Verdict`]. A report is a hint, never a grant: the
//! compositor decides what to do with it (REQ-AUTH-011).

use crate::wire::{Reader, Writer};
use crate::{HEADER_LEN, PREFIX_LEN, VERSION};

/// Largest frame in bytes, prefix included.
pub const MAX_FRAME_LEN: usize = 64;
const MAX_BODY: usize = MAX_FRAME_LEN - PREFIX_LEN;
const MIN_BODY: usize = HEADER_LEN - PREFIX_LEN;

/// What the bridge tells the compositor. None of it unlocks.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Report {
    /// logind `Lock`. Wire kind 16.
    LockRequested,
    /// logind `PrepareForSleep(true)`, with a nonce the bridge minted. Wire kind 17.
    PrepareForSleep {
        /// Echoed when the compositor releases the inhibitor.
        nonce: u64,
    },
    /// logind `Unlock`. The compositor ignores it. Wire kind 19.
    LogindUnlock,
}

/// Why a bridge frame was not encoded or decoded. No variant carries payload bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    /// The output buffer is shorter than the frame, which has this size.
    BufferTooSmall(usize),
    /// The input ends before the frame does; the frame has this size.
    Truncated(usize),
    /// The prefix declares a body outside the bound.
    BadLength(u32),
    /// The version byte is not [`VERSION`].
    UnsupportedVersion(u8),
    /// The kind byte is not a message of this direction.
    UnknownKind(u8),
    /// The payload does not have the size of its kind.
    BadPayload(u8),
}

fn encode_frame(
    out: &mut [u8],
    kind: u8,
    payload_len: usize,
    fill: impl FnOnce(&mut Writer<'_>) -> Option<()>,
) -> Result<usize, Error> {
    let needed = HEADER_LEN.saturating_add(payload_len);
    let small = Error::BufferTooSmall(needed);
    let mut writer = Writer::new(out.get_mut(..needed).ok_or(small)?);
    let body = u32::try_from(payload_len.saturating_add(MIN_BODY)).map_err(|_| small)?;
    writer.put(&body.to_le_bytes()).ok_or(small)?;
    writer.put(&[VERSION, kind]).ok_or(small)?;
    fill(&mut writer).ok_or(small)?;
    Ok(needed)
}

/// Size of the whole frame from its prefix, before any body byte is read.
///
/// # Errors
///
/// Returns [`Error::BadLength`] for a declared body shorter than the two header
/// bytes, or longer than [`MAX_FRAME_LEN`] leaves room for after the 4-byte prefix.
pub fn frame_len(prefix: [u8; PREFIX_LEN]) -> Result<usize, Error> {
    let declared = u32::from_le_bytes(prefix);
    match usize::try_from(declared) {
        Ok(body @ MIN_BODY..=MAX_BODY) => Ok(body.saturating_add(PREFIX_LEN)),
        _ => Err(Error::BadLength(declared)),
    }
}

/// Splits one frame into its kind and payload reader, with the frame length.
fn decode_frame(input: &[u8]) -> Result<(u8, Reader<'_>, usize), Error> {
    let (prefix, _) = input
        .split_first_chunk::<PREFIX_LEN>()
        .ok_or(Error::Truncated(PREFIX_LEN))?;
    let needed = frame_len(*prefix)?;
    let frame = input.get(..needed).ok_or(Error::Truncated(needed))?;
    let mut body = Reader::new(frame.get(PREFIX_LEN..).unwrap_or_default());
    let [version, kind] = body.array().ok_or(Error::BadPayload(0))?;
    if version != VERSION {
        return Err(Error::UnsupportedVersion(version));
    }
    Ok((kind, body, needed))
}

impl Report {
    /// Writes the frame to the start of `out`, leaving it untouched if it does not fit.
    ///
    /// # Errors
    ///
    /// Returns [`Error::BufferTooSmall`] if `out` is shorter than the frame.
    pub fn encode(&self, out: &mut [u8]) -> Result<usize, Error> {
        match self {
            Self::LockRequested => encode_frame(out, 16, 0, |_| Some(())),
            Self::PrepareForSleep { nonce } => {
                encode_frame(out, 17, 8, |w| w.put(&nonce.to_le_bytes()))
            }
            Self::LogindUnlock => encode_frame(out, 19, 0, |_| Some(())),
        }
    }

    /// Decodes the frame at the start of `input`; returns the report and the frame length.
    ///
    /// # Errors
    ///
    /// Any [`Error`] other than [`Error::Truncated`] means the peer broke the protocol.
    pub fn decode(input: &[u8]) -> Result<(Self, usize), Error> {
        let (kind, mut body, used) = decode_frame(input)?;
        let report = match kind {
            16 => Some(Self::LockRequested),
            17 => body.u64().map(|nonce| Self::PrepareForSleep { nonce }),
            19 => Some(Self::LogindUnlock),
            found => return Err(Error::UnknownKind(found)),
        };
        match report {
            Some(report) if body.remaining() == 0 => Ok((report, used)),
            _ => Err(Error::BadPayload(kind)),
        }
    }
}
