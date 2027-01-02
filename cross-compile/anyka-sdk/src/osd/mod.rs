// SPDX-License-Identifier: GPL-3.0-or-later
//! OSD font loading, 4bpp canvas drawing, and ISP overlay control.
//!
//! The module owns the ASCII font table, renders glyphs, edges, and clears
//! into a caller-provided 4bpp canvas, and programs the ISP through the
//! vendor user-parameter ioctls. The rendering and payload layers are pure
//! software and host-testable; only [`Osd`] touches hardware.

use std::io;

use thiserror::Error;

use crate::sys::ion::IonError;
use crate::vi::ViError;

mod canvas;
mod font;
mod session;
pub(crate) mod user_param;

pub(crate) use canvas::Canvas;
pub use font::Font;
pub use session::Osd;

#[cfg(test)]
mod tests;

/// Video channel that owns an OSD canvas.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OsdChannel {
    /// Main (high-resolution) channel.
    Main,
    /// Sub (low-resolution) channel.
    Sub,
}

/// Palette indices and blend alpha used when drawing OSD text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OsdStyle {
    /// Palette index for glyph front pixels (0..=15).
    pub foreground: u8,
    /// Palette index for glyph background pixels (0..=15).
    pub background: u8,
    /// Palette index for the one-pixel edge (0..=15).
    pub edge: u8,
    /// Blend alpha in 1..=100; the ISP receives `alpha * 15 / 100`.
    /// Larger values are more transparent (vendor `CRYSTAL_CLEAR_ALPHA = 15`).
    pub alpha: u8,
}

impl Default for OsdStyle {
    fn default() -> Self {
        Self {
            foreground: 1,
            background: 2,
            edge: 2,
            alpha: 80,
        }
    }
}

impl OsdStyle {
    /// Validates that palette indices are 0..=15 and alpha is 1..=100.
    ///
    /// # Errors
    ///
    /// Returns [`OsdError::InvalidStyle`] when any field is out of range.
    pub fn validate(&self) -> Result<(), OsdError> {
        if self.foreground > 15
            || self.background > 15
            || self.edge > 15
            || self.alpha == 0
            || self.alpha > 100
        {
            return Err(OsdError::InvalidStyle);
        }
        Ok(())
    }

    /// The vendor `ak_osd_set_alpha` transform: `(15 * alpha) / 100`.
    pub(crate) fn internal_alpha(&self) -> u8 {
        let scaled = 15u16 * u16::from(self.alpha);
        let internal = scaled / 100;
        // 15 * 100 / 100 = 15, so the result always fits in u8.
        internal as u8
    }
}

/// Errors from OSD font loading, canvas drawing, and ISP overlay control.
#[derive(Debug, Error)]
pub enum OsdError {
    /// Font file or device I/O failed.
    #[error("OSD I/O error: {0}")]
    Io(#[from] io::Error),
    /// An ISP user-parameter ioctl failed.
    #[error("ISP user parameter ioctl failed: {0}")]
    Isp(io::Error),
    /// The VI session is not configured or cannot supply its geometry.
    #[error("VI session unavailable: {0}")]
    Vi(#[from] ViError),
    /// Another OSD session already owns the ISP overlay planes.
    #[error("another OSD session is already open")]
    AlreadyOpen,
    /// An ION canvas allocation failed.
    #[error("ION allocation failed: {0}")]
    Ion(#[from] IonError),
    /// The font file is missing, truncated, or has an unsupported size.
    #[error("invalid OSD font file")]
    InvalidFont,
    /// A glyph code is outside the ASCII table the font file provides.
    #[error("glyph code 0x{0:04x} is outside the ASCII table")]
    UnsupportedGlyph(u16),
    /// A palette index or alpha value is out of range.
    #[error("invalid OSD style: palette indices must be 0..=15 and alpha 1..=100")]
    InvalidStyle,
    /// A rectangle is outside the canvas or has invalid dimensions.
    #[error("invalid OSD rectangle")]
    InvalidRect,
    /// No canvas is configured for the channel yet.
    #[error("no OSD canvas is configured for this channel")]
    NotConfigured,
    /// A drawing or clearing origin lies outside the canvas.
    #[error("OSD origin is out of bounds")]
    OutOfBounds,
    /// The glyph list is empty or exceeds the vendor limit of 128 glyphs.
    #[error("glyph count must be in 1..=128")]
    GlyphCount,
}
