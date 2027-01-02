// SPDX-License-Identifier: GPL-3.0-or-later
//! ASCII font table loading.
//!
//! The camera font file (`/usr/local/ak_font_16.bin`) holds GB2312 data;
//! only the first `128 * glyph_bytes` bytes are the ASCII table used here.
//! Each glyph is `size * size / 16` bytes, laid out row-major with MSB-first
//! bits, `size / 2` pixels wide and `size` pixels tall. Rows are packed
//! continuously with no byte padding, so odd-width rows cross byte boundaries.

use std::fs::File;
use std::io::Read;
use std::path::Path;

use super::{OsdChannel, OsdError};

const MIN_FONT_SIZE: u16 = 16;
const MAX_FONT_SIZE: u16 = 96;
const ASCII_GLYPHS: usize = 128;

/// An ASCII font table loaded from the camera font file.
#[derive(Debug)]
pub struct Font {
    file_size: u16,
    glyph_bytes: usize,
    ascii: Vec<u8>,
}

impl Font {
    /// Load the ASCII font table of `size` pixels from `path`.
    ///
    /// # Errors
    ///
    /// Returns [`OsdError::InvalidFont`] when the size is unsupported or the
    /// file does not contain the full ASCII table, and [`OsdError::Io`] when
    /// the file cannot be read.
    pub fn load(path: &Path, size: u16) -> Result<Self, OsdError> {
        Self::check_size(size)?;
        let glyph_bytes = Self::glyph_bytes(size);
        let mut ascii = vec![0u8; ASCII_GLYPHS * glyph_bytes];
        let mut file = File::open(path)?;
        file.read_exact(&mut ascii).map_err(|error| {
            if error.kind() == std::io::ErrorKind::UnexpectedEof {
                OsdError::InvalidFont
            } else {
                OsdError::Io(error)
            }
        })?;
        Self::from_ascii_bytes(size, &ascii)
    }

    /// The font size in pixels as stored in the file.
    pub fn size(&self) -> u16 {
        self.file_size
    }

    /// The drawn glyph height for a channel: the main channel draws glyphs
    /// at twice the file size, the sub channel at the file size.
    pub fn glyph_height(&self, channel: OsdChannel) -> u32 {
        let size = u32::from(self.file_size);
        match channel {
            OsdChannel::Main => 2 * size,
            OsdChannel::Sub => size,
        }
    }

    /// The horizontal advance between ASCII glyphs: half the glyph height.
    pub fn advance(&self, channel: OsdChannel) -> u32 {
        self.glyph_height(channel) / 2
    }

    /// The glyph bitmap for an ASCII code, or `None` for non-ASCII codes.
    pub(crate) fn glyph(&self, code: u16) -> Option<&[u8]> {
        if usize::from(code) >= ASCII_GLYPHS {
            return None;
        }
        let start = usize::from(code) * self.glyph_bytes;
        Some(&self.ascii[start..start + self.glyph_bytes])
    }

    fn check_size(size: u16) -> Result<(), OsdError> {
        if !(MIN_FONT_SIZE..=MAX_FONT_SIZE).contains(&size) || !size.is_multiple_of(8) {
            return Err(OsdError::InvalidFont);
        }
        Ok(())
    }

    const fn glyph_bytes(size: u16) -> usize {
        // Sizes are multiples of 8, so size * size is a multiple of 16.
        (size as usize * size as usize) / 16
    }

    pub(crate) fn from_ascii_bytes(size: u16, bytes: &[u8]) -> Result<Self, OsdError> {
        Self::check_size(size)?;
        let glyph_bytes = Self::glyph_bytes(size);
        if bytes.len() < ASCII_GLYPHS * glyph_bytes {
            return Err(OsdError::InvalidFont);
        }
        Ok(Self {
            file_size: size,
            glyph_bytes,
            ascii: bytes[..ASCII_GLYPHS * glyph_bytes].to_vec(),
        })
    }
}

#[cfg(test)]
mod tests;
