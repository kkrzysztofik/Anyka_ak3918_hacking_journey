// SPDX-License-Identifier: GPL-3.0-or-later
//! 4bpp paletted OSD canvas drawing.
//!
//! Two pixels live in one byte: even x is the low nibble, odd x the high
//! nibble. Glyph cells are nearest-neighbour scaled from the font file
//! bitmap, filled with the style foreground/background palette indices,
//! and then a one-pixel four-neighbour edge is painted around front pixels,
//! mirroring the vendor `draw_one_font`/`draw_edge` path.

use super::{Font, OsdError, OsdStyle};

/// Vendor limit for one string draw.
const MAX_GLYPHS: usize = 128;

/// A 4bpp paletted drawing surface over caller-provided bytes.
pub(crate) struct Canvas<'a> {
    bytes: &'a mut [u8],
    width: u32,
    height: u32,
}

impl<'a> Canvas<'a> {
    /// Wrap `bytes` as a `width` x `height` 4bpp canvas.
    ///
    /// # Errors
    ///
    /// Returns [`OsdError::InvalidRect`] when the dimensions are not positive
    /// even numbers or `bytes` is too small for `width * height / 2` bytes.
    pub(crate) fn new(bytes: &'a mut [u8], width: u32, height: u32) -> Result<Self, OsdError> {
        if width == 0 || height == 0 || !width.is_multiple_of(2) || !height.is_multiple_of(2) {
            return Err(OsdError::InvalidRect);
        }
        let needed = (width as usize * height as usize) / 2;
        if bytes.len() < needed {
            return Err(OsdError::InvalidRect);
        }
        Ok(Self {
            bytes,
            width,
            height,
        })
    }

    /// Draw `glyphs` at (`x`, `y`) with each glyph `glyph_height` pixels
    /// tall, then paint the edge colour around the front pixels.
    ///
    /// The one-pixel halo around the drawn cells is reset to the background
    /// before edges are painted, so redrawing at the same origin does not leave
    /// stale outline pixels. Removed trailing cells need `clear` or space
    /// padding from the caller.
    ///
    /// # Errors
    ///
    /// Returns [`OsdError::GlyphCount`] for empty or oversized glyph lists,
    /// [`OsdError::UnsupportedGlyph`] for codes >= 0x80, and
    /// [`OsdError::OutOfBounds`]/[`OsdError::InvalidRect`] for origins or
    /// geometry outside the canvas, including when no glyph fits before the
    /// right edge. Rejected calls never touch the canvas.
    pub(crate) fn draw_str(
        &mut self,
        font: &Font,
        glyph_height: u32,
        style: &OsdStyle,
        x: i32,
        y: i32,
        glyphs: &[u16],
    ) -> Result<(), OsdError> {
        if glyphs.is_empty() || glyphs.len() > MAX_GLYPHS {
            return Err(OsdError::GlyphCount);
        }
        for code in glyphs {
            if *code >= 0x80 {
                return Err(OsdError::UnsupportedGlyph(*code));
            }
        }
        if x < 0 || y < 0 {
            return Err(OsdError::OutOfBounds);
        }
        if glyph_height == 0 {
            return Err(OsdError::InvalidRect);
        }
        let origin_y = u32::try_from(y).map_err(|_| OsdError::OutOfBounds)?;
        if u64::from(origin_y) + u64::from(glyph_height) > u64::from(self.height) {
            return Err(OsdError::OutOfBounds);
        }
        let origin_x = match u32::try_from(x) {
            Ok(value) if value < self.width => value,
            _ => return Err(OsdError::OutOfBounds),
        };

        let cell_width = glyph_height / 2;
        let file_size = u32::from(font.size());
        let src_width = file_size / 2;
        let mut cursor_x = origin_x;
        let mut drawn: Option<(u32, u32, u32, u32)> = None;

        for code in glyphs {
            // Stop before a glyph that would cross the right edge, matching
            // the vendor behaviour; it is not drawn at all.
            if u64::from(cursor_x) + u64::from(cell_width) > u64::from(self.width) {
                break;
            }
            let glyph = font.glyph(*code).ok_or(OsdError::UnsupportedGlyph(*code))?;
            for row in 0..glyph_height {
                let src_y =
                    (u64::from(row) * u64::from(file_size) / u64::from(glyph_height)) as usize;
                for col in 0..cell_width {
                    let src_x =
                        (u64::from(col) * u64::from(src_width) / u64::from(cell_width)) as usize;
                    let bit = src_y * src_width as usize + src_x;
                    let byte = glyph[bit / 8];
                    let front = (byte >> (7 - (bit % 8))) & 1 != 0;
                    let value = if front {
                        style.foreground
                    } else {
                        style.background
                    };
                    self.set_pixel(cursor_x + col, origin_y + row, value);
                }
            }
            drawn = Some(match drawn {
                None => (
                    cursor_x,
                    origin_y,
                    cursor_x + cell_width,
                    origin_y + glyph_height,
                ),
                Some((min_x, min_y, max_x, max_y)) => (
                    min_x,
                    min_y,
                    max_x.max(cursor_x + cell_width),
                    max_y.max(origin_y + glyph_height),
                ),
            });
            cursor_x += cell_width;
        }

        let Some((min_x, min_y, max_x, max_y)) = drawn else {
            return Err(OsdError::OutOfBounds);
        };

        let x0 = min_x.saturating_sub(1);
        let y0 = min_y.saturating_sub(1);
        let x1 = (max_x + 1).min(self.width);
        let y1 = (max_y + 1).min(self.height);
        for py in y0..y1 {
            for px in x0..x1 {
                if px < min_x || px >= max_x || py < min_y || py >= max_y {
                    self.set_pixel(px, py, style.background);
                }
            }
        }
        self.draw_edge(x0, y0, x1, y1, style);
        Ok(())
    }

    /// Zero the pixels of the rectangle at (`x`, `y`), clamped to the canvas
    /// and nibble-exact for odd origins and sizes.
    ///
    /// # Errors
    ///
    /// Returns [`OsdError::OutOfBounds`] when the origin is outside the
    /// canvas.
    pub(crate) fn clear(
        &mut self,
        x: i32,
        y: i32,
        width: u32,
        height: u32,
    ) -> Result<(), OsdError> {
        if x < 0 || y < 0 {
            return Err(OsdError::OutOfBounds);
        }
        let origin_x = match u32::try_from(x) {
            Ok(value) if value < self.width => value,
            _ => return Err(OsdError::OutOfBounds),
        };
        let origin_y = match u32::try_from(y) {
            Ok(value) if value < self.height => value,
            _ => return Err(OsdError::OutOfBounds),
        };
        let end_x = (u64::from(origin_x) + u64::from(width)).min(u64::from(self.width)) as u32;
        let end_y = (u64::from(origin_y) + u64::from(height)).min(u64::from(self.height)) as u32;
        if end_x <= origin_x || end_y <= origin_y {
            return Ok(());
        }
        let row_bytes = self.width as usize / 2;
        let first_byte = origin_x as usize / 2;
        let last_byte = (end_x - 1) as usize / 2;
        for py in origin_y..end_y {
            let row = py as usize * row_bytes;
            for byte_index in first_byte..=last_byte {
                let low_pixel = 2 * byte_index;
                let mut value = self.bytes[row + byte_index];
                // The even pixel of the byte sits in the rect only when it is
                // not before the origin; the odd pixel only when below end.
                if low_pixel >= origin_x as usize {
                    value &= 0xf0;
                }
                if low_pixel + 1 < end_x as usize {
                    value &= 0x0f;
                }
                self.bytes[row + byte_index] = value;
            }
        }
        Ok(())
    }

    /// Paint the edge colour on non-front pixels with a front four-neighbour
    /// inside the one-pixel expanded drawn bounding box. Foreground rows are
    /// snapshotted before painting, so an edge colour equal to the foreground
    /// cannot propagate across the box.
    fn draw_edge(&mut self, x0: u32, y0: u32, x1: u32, y1: u32, style: &OsdStyle) {
        let row_len = (x1 - x0) as usize;
        let mut prev = vec![false; row_len];
        let mut cur = self.foreground_row(y0, x0, x1, style.foreground);
        let mut next = if y0 + 1 < y1 {
            self.foreground_row(y0 + 1, x0, x1, style.foreground)
        } else {
            vec![false; row_len]
        };
        for py in y0..y1 {
            let mut edges = Vec::new();
            for (index, px) in (x0..x1).enumerate() {
                if cur[index] {
                    continue;
                }
                let adjacent = (index > 0 && cur[index - 1])
                    || (index + 1 < row_len && cur[index + 1])
                    || prev[index]
                    || next[index];
                if adjacent {
                    edges.push(px);
                }
            }
            for px in edges {
                self.set_pixel(px, py, style.edge);
            }
            prev = cur;
            cur = next;
            let next_y = py + 2;
            next = if next_y < y1 {
                self.foreground_row(next_y, x0, x1, style.foreground)
            } else {
                vec![false; row_len]
            };
        }
    }

    fn foreground_row(&self, y: u32, x0: u32, x1: u32, foreground: u8) -> Vec<bool> {
        (x0..x1)
            .map(|x| self.get_pixel(x, y) == foreground)
            .collect()
    }

    fn get_pixel(&self, x: u32, y: u32) -> u8 {
        let byte = self.bytes[(y as usize) * (self.width as usize / 2) + (x as usize) / 2];
        if x.is_multiple_of(2) {
            byte & 0x0f
        } else {
            (byte & 0xf0) >> 4
        }
    }

    fn set_pixel(&mut self, x: u32, y: u32, value: u8) {
        let index = (y as usize) * (self.width as usize / 2) + (x as usize) / 2;
        if x.is_multiple_of(2) {
            self.bytes[index] = (self.bytes[index] & 0xf0) | (value & 0x0f);
        } else {
            self.bytes[index] = (self.bytes[index] & 0x0f) | ((value & 0x0f) << 4);
        }
    }
}

#[cfg(test)]
mod tests;
