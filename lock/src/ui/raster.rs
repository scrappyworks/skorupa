//! Software rasterizer for the credential prompt (REQ-TRUST-001). It draws
//! one dot per entered character, with no text and no dependency, into a
//! caller-owned XRGB8888 buffer.

use std::fmt;

/// Largest edge accepted, in pixels, so a size from the compositor cannot
/// make the prompt allocate without bound.
pub const MAX_SIDE: u32 = 8192;
/// Most dots drawn; longer passwords show this many.
pub const MAX_DOTS: u32 = 32;
/// Narrowest width that fits [`MAX_DOTS`] one-pixel dots with their gaps.
pub const MIN_WIDTH: u32 = 2 * MAX_DOTS - 1;
pub const BACKGROUND: u32 = 0xff10_1418;
pub const DOT: u32 = 0xffe8_ecf0;

/// A validated buffer size.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Size {
    width: u32,
    height: u32,
}

/// A width outside `MIN_WIDTH..=MAX_SIDE`, a height outside `1..=MAX_SIDE`, or a
/// buffer of the wrong length.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    BadSize,
    BadBuffer,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::BadSize => "prompt size is out of range",
            Self::BadBuffer => "prompt buffer has the wrong length",
        })
    }
}

impl std::error::Error for Error {}

impl Size {
    /// # Errors
    ///
    /// [`Error::BadSize`] unless the width is in `MIN_WIDTH..=MAX_SIDE` and the
    /// height is in `1..=MAX_SIDE`.
    pub const fn new(width: u32, height: u32) -> Result<Self, Error> {
        if width < MIN_WIDTH || height == 0 || width > MAX_SIDE || height > MAX_SIDE {
            return Err(Error::BadSize);
        }
        Ok(Self { width, height })
    }

    /// Pixels in the buffer.
    #[must_use]
    pub const fn pixels(self) -> usize {
        self.width as usize * self.height as usize
    }
}

/// Draws `dots` dots, at most [`MAX_DOTS`], centered in `out`.
///
/// # Errors
///
/// [`Error::BadBuffer`] when `out` does not hold exactly [`Size::pixels`].
pub fn draw(size: Size, dots: usize, out: &mut [u32]) -> Result<(), Error> {
    if out.len() != size.pixels() {
        return Err(Error::BadBuffer);
    }
    out.fill(BACKGROUND);
    let count = u32::try_from(dots).unwrap_or(MAX_DOTS).min(MAX_DOTS);
    let edge = (size.height / 8)
        .min(size.width / (2 * MAX_DOTS + 1))
        .max(1);
    // Each dot has a gap of one edge to its right; the row is centered.
    let row = (count * 2).saturating_sub(1) * edge;
    let left = size.width.saturating_sub(row) / 2;
    let top = size.height.saturating_sub(edge) / 2;
    for index in 0..count {
        let x0 = left + index * 2 * edge;
        for y in top..(top + edge).min(size.height) {
            for x in x0..(x0 + edge).min(size.width) {
                if let Some(pixel) = out.get_mut(y as usize * size.width as usize + x as usize) {
                    *pixel = DOT;
                }
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests;
