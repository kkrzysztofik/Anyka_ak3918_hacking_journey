// SPDX-License-Identifier: GPL-3.0-or-later
//! ION-backed OSD session and ISP overlay control.
//!
//! The session owns one drawing canvas and one ping-pong DMA buffer per
//! video channel, both from ION, and registers them with the ISP through
//! the user-parameter ioctls. The ISP context attribute carries the canvas
//! address, geometry, and the rect position set by [`Osd::set_rect`],
//! mirroring the vendor `draw_osd` payload.

use crate::sys::ion::{IonBuffer, IonPool};
use crate::sys::isp::IspDevice;
use crate::vi::Resolution;

use super::user_param::{self, DEFAULT_COLOR_TABLE};
use super::{Canvas, Font, OsdChannel, OsdError, OsdStyle};

/// Main-channel canvas width cap, matching `ak_osd_get_max_rect`.
const MAIN_CANVAS_MAX_WIDTH: u32 = 1024;
/// Sub-channel canvas width cap, matching `ak_osd_get_max_rect`.
const SUB_CANVAS_MAX_WIDTH: u32 = 640;

/// Maximum canvas dimensions for a channel: width capped at 1024 (main)
/// or 640 (sub), height unchanged.
pub(crate) fn channel_canvas_max(video: Resolution, channel: OsdChannel) -> Resolution {
    let max_width = match channel {
        OsdChannel::Main => MAIN_CANVAS_MAX_WIDTH,
        OsdChannel::Sub => SUB_CANVAS_MAX_WIDTH,
    };
    Resolution {
        width: video.width.min(max_width),
        height: video.height,
    }
}

/// Validates a canvas rect against the video and channel caps.
pub(crate) fn validate_rect(
    video: Resolution,
    max_canvas: Resolution,
    glyph_height: u32,
    x: i32,
    y: i32,
    width: u32,
    height: u32,
) -> Result<(), OsdError> {
    if x < 0 || y < 0 {
        return Err(OsdError::InvalidRect);
    }
    if width == 0 || !width.is_multiple_of(2) || height == 0 || !height.is_multiple_of(2) {
        return Err(OsdError::InvalidRect);
    }
    if width < glyph_height || height < glyph_height {
        return Err(OsdError::InvalidRect);
    }
    if width > max_canvas.width || height > max_canvas.height {
        return Err(OsdError::InvalidRect);
    }
    let x = u64::try_from(x).map_err(|_| OsdError::InvalidRect)?;
    let y = u64::try_from(y).map_err(|_| OsdError::InvalidRect)?;
    if x + u64::from(width) > u64::from(video.width)
        || y + u64::from(height) > u64::from(video.height)
    {
        return Err(OsdError::InvalidRect);
    }
    Ok(())
}

struct CanvasBuffers {
    width: u32,
    height: u32,
    bitmap: IonBuffer,
    dma: IonBuffer,
}

struct ChannelState {
    video: Resolution,
    canvas: Option<CanvasBuffers>,
    x: i32,
    y: i32,
}

/// An OSD session: one ION-backed canvas per video channel, registered
/// with the ISP through user-parameter ioctls.
pub struct Osd {
    pool: IonPool,
    isp: IspDevice,
    font: Font,
    style: OsdStyle,
    main: ChannelState,
    sub: ChannelState,
}

impl Osd {
    /// Opens the OSD session: opens `/dev/isp_char`, uploads the default
    /// colour table, and initialises the channel states. No canvas is
    /// allocated until [`Osd::set_rect`] succeeds.
    ///
    /// # Errors
    ///
    /// Returns [`OsdError::InvalidRect`] for a zero resolution,
    /// [`OsdError::Isp`] when the ISP device cannot be opened or the
    /// colour table is rejected.
    pub fn open(
        pool: IonPool,
        font: Font,
        main: Resolution,
        sub: Resolution,
    ) -> Result<Self, OsdError> {
        for resolution in [main, sub] {
            if resolution.width == 0 || resolution.height == 0 {
                return Err(OsdError::InvalidRect);
            }
        }
        let isp = IspDevice::open().map_err(OsdError::Isp)?;
        isp.set_user_param(&user_param::color_table(&DEFAULT_COLOR_TABLE))
            .map_err(OsdError::Isp)?;
        Ok(Self {
            pool,
            isp,
            font,
            style: OsdStyle::default(),
            main: ChannelState {
                video: main,
                canvas: None,
                x: 0,
                y: 0,
            },
            sub: ChannelState {
                video: sub,
                canvas: None,
                x: 0,
                y: 0,
            },
        })
    }

    /// The maximum canvas dimensions for a channel.
    pub fn channel_dims(&self, channel: OsdChannel) -> Result<Resolution, OsdError> {
        let video = match channel {
            OsdChannel::Main => self.main.video,
            OsdChannel::Sub => self.sub.video,
        };
        Ok(channel_canvas_max(video, channel))
    }

    /// Physical address of the channel's registered OSD DMA buffer, or
    /// [`OsdError::NotConfigured`] before [`Osd::set_rect`] succeeds. Useful
    /// for correlating ISP driver logs with this session.
    ///
    /// # Errors
    ///
    /// Returns [`OsdError::NotConfigured`] when the channel has no canvas.
    pub fn dma_phys(&self, channel: OsdChannel) -> Result<u32, OsdError> {
        let state = match channel {
            OsdChannel::Main => &self.main,
            OsdChannel::Sub => &self.sub,
        };
        state
            .canvas
            .as_ref()
            .map(|canvas| canvas.dma.phys())
            .ok_or(OsdError::NotConfigured)
    }

    /// Sets the drawing style. Existing canvas pixels keep their old palette
    /// indices; the next draw or enable uses the new style.
    ///
    /// # Errors
    ///
    /// Returns [`OsdError::InvalidStyle`] when the style is out of range.
    pub fn set_style(&mut self, style: OsdStyle) -> Result<(), OsdError> {
        style.validate()?;
        self.style = style;
        Ok(())
    }

    /// Positions and (re)sizes the channel canvas.
    ///
    /// When the dimensions do not change, only the position is updated. When
    /// they change, fresh ION buffers are allocated and the channel MEM
    /// attribute is sent; on failure the new buffers are dropped and the
    /// previous working canvas is kept.
    ///
    /// # Errors
    ///
    /// Returns [`OsdError::InvalidRect`] for an out-of-bounds or badly
    /// aligned rect, [`OsdError::Ion`] on allocation failure, and
    /// [`OsdError::Isp`] when the MEM attribute is rejected.
    pub fn set_rect(
        &mut self,
        channel: OsdChannel,
        x: i32,
        y: i32,
        width: u32,
        height: u32,
    ) -> Result<(), OsdError> {
        let video = match channel {
            OsdChannel::Main => self.main.video,
            OsdChannel::Sub => self.sub.video,
        };
        validate_rect(
            video,
            channel_canvas_max(video, channel),
            self.font.glyph_height(channel),
            x,
            y,
            width,
            height,
        )?;
        let state = match channel {
            OsdChannel::Main => &mut self.main,
            OsdChannel::Sub => &mut self.sub,
        };
        if let Some(canvas) = &state.canvas
            && canvas.width == width
            && canvas.height == height
        {
            state.x = x;
            state.y = y;
            return Ok(());
        }
        let bitmap_size = (width as usize * height as usize) / 2;
        let dma_size = width as usize * height as usize;
        let dma_size32 = u32::try_from(dma_size).map_err(|_| OsdError::InvalidRect)?;
        let bitmap = self.pool.alloc(bitmap_size)?;
        let dma = self.pool.alloc(dma_size)?;
        self.isp
            .set_user_param(&user_param::osd_mem(channel, dma.phys(), dma_size32))
            .map_err(OsdError::Isp)?;
        state.canvas = Some(CanvasBuffers {
            width,
            height,
            bitmap,
            dma,
        });
        state.x = x;
        state.y = y;
        Ok(())
    }

    /// Draws ASCII glyphs into the channel canvas, each `glyph_height`
    /// pixels tall, then registers the canvas with the ISP.
    ///
    /// # Errors
    ///
    /// Returns [`OsdError::NotConfigured`] without a canvas, the errors of
    /// the canvas draw (glyphs, bounds), and [`OsdError::Isp`] when the
    /// context attribute is rejected.
    pub fn draw_str(
        &mut self,
        channel: OsdChannel,
        x: i32,
        y: i32,
        glyphs: &[u16],
    ) -> Result<(), OsdError> {
        {
            let state = match channel {
                OsdChannel::Main => &mut self.main,
                OsdChannel::Sub => &mut self.sub,
            };
            let canvas = state.canvas.as_mut().ok_or(OsdError::NotConfigured)?;
            let mut surface = Canvas::new(canvas.bitmap.bytes_mut(), canvas.width, canvas.height)?;
            surface.draw_str(
                &self.font,
                self.font.glyph_height(channel),
                &self.style,
                x,
                y,
                glyphs,
            )?;
        }
        self.send_context(channel)
    }

    /// Zeroes a rectangle in the channel canvas, then registers the canvas
    /// with the ISP.
    ///
    /// # Errors
    ///
    /// Returns [`OsdError::NotConfigured`] without a canvas,
    /// [`OsdError::OutOfBounds`] for an origin outside the canvas, and
    /// [`OsdError::Isp`] when the context attribute is rejected.
    pub fn clear(
        &mut self,
        channel: OsdChannel,
        x: i32,
        y: i32,
        width: u32,
        height: u32,
    ) -> Result<(), OsdError> {
        {
            let state = match channel {
                OsdChannel::Main => &mut self.main,
                OsdChannel::Sub => &mut self.sub,
            };
            let canvas = state.canvas.as_mut().ok_or(OsdError::NotConfigured)?;
            let mut surface = Canvas::new(canvas.bitmap.bytes_mut(), canvas.width, canvas.height)?;
            surface.clear(x, y, width, height)?;
        }
        self.send_context(channel)
    }

    /// Enables or disables the channel overlay. Enabling requires a
    /// configured canvas and re-sends its context attribute.
    ///
    /// # Errors
    ///
    /// Returns [`OsdError::NotConfigured`] when enabling without a canvas
    /// and [`OsdError::Isp`] when the context attribute is rejected.
    pub fn set_enabled(&mut self, channel: OsdChannel, enabled: bool) -> Result<(), OsdError> {
        if enabled {
            self.send_context(channel)
        } else {
            self.isp
                .set_user_param(&user_param::osd_disabled(channel))
                .map_err(OsdError::Isp)
        }
    }

    /// Sends the channel context attribute with the current rect position,
    /// canvas geometry, style alpha, and `enable = 1`.
    fn send_context(&mut self, channel: OsdChannel) -> Result<(), OsdError> {
        let state = match channel {
            OsdChannel::Main => &self.main,
            OsdChannel::Sub => &self.sub,
        };
        let canvas = state.canvas.as_ref().ok_or(OsdError::NotConfigured)?;
        let x = u16::try_from(state.x).map_err(|_| OsdError::OutOfBounds)?;
        let y = u16::try_from(state.y).map_err(|_| OsdError::OutOfBounds)?;
        let alpha = u16::from(self.style.internal_alpha());
        self.isp
            .set_user_param(&user_param::osd_context(
                channel,
                canvas.bitmap.phys(),
                canvas.width,
                canvas.height,
                x,
                y,
                alpha,
                1,
            ))
            .map_err(OsdError::Isp)
    }
}

impl Drop for Osd {
    fn drop(&mut self) {
        // Best effort: disable both channels even when one call fails.
        for channel in [OsdChannel::Main, OsdChannel::Sub] {
            let _ = self.isp.set_user_param(&user_param::osd_disabled(channel));
        }
    }
}

#[cfg(test)]
mod tests;
