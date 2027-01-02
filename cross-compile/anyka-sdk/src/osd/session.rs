// SPDX-License-Identifier: GPL-3.0-or-later
//! ION-backed OSD session and ISP overlay control.
//!
//! The session owns one drawing canvas and one ping-pong DMA buffer per
//! video channel, both from ION, and registers them with the ISP through
//! the user-parameter ioctls. The ISP context attribute carries the canvas
//! address, geometry, and the rect position set by [`Osd::set_rect`],
//! mirroring the vendor `draw_osd` payload.

use std::sync::atomic::{AtomicBool, Ordering};

use crate::sys::ion::{IonBuffer, IonPool};
use crate::sys::isp::IspDevice;
use crate::vi::{Resolution, Vi};

use super::user_param::{self, DEFAULT_COLOR_TABLE};
use super::{Canvas, Font, OsdChannel, OsdError, OsdStyle};

/// Main-channel canvas width cap, matching `ak_osd_get_max_rect`.
const MAIN_CANVAS_MAX_WIDTH: u32 = 1024;
/// Sub-channel canvas width cap, matching `ak_osd_get_max_rect`.
const SUB_CANVAS_MAX_WIDTH: u32 = 640;

static OSD_OWNER: AtomicBool = AtomicBool::new(false);

struct OsdOwner;

impl OsdOwner {
    fn claim() -> Result<Self, OsdError> {
        OSD_OWNER
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .map(|_| Self)
            .map_err(|_| OsdError::AlreadyOpen)
    }
}

impl Drop for OsdOwner {
    fn drop(&mut self) {
        OSD_OWNER.store(false, Ordering::Release);
    }
}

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
    _dma: IonBuffer,
}

struct ChannelState {
    video: Resolution,
    canvas: Option<CanvasBuffers>,
    x: i32,
    y: i32,
}

/// An OSD session: one ION-backed canvas per video channel, registered
/// with the ISP through user-parameter ioctls.
///
/// Keep the owning VI capture stream active while enabling, drawing, or
/// dropping the session: the ISP applies OSD context updates from the frame
/// interrupt, so disabling after capture stops can block in the driver.
pub struct Osd {
    pool: IonPool,
    isp: IspDevice,
    font: Font,
    style: OsdStyle,
    main: ChannelState,
    sub: ChannelState,
    // Declared last so exclusive ownership is released after buffers drop.
    _owner: OsdOwner,
}

impl Osd {
    /// Opens the OSD session on the VI session's shared ISP device, using the
    /// VI session's normalized channel resolutions, uploads the default colour
    /// table, and initialises the channel states. No canvas is allocated until
    /// [`Osd::set_rect`] succeeds. Only one OSD session may be open per process.
    ///
    /// The VI session must already have completed [`Vi::set_channel_attr`].
    ///
    /// # Errors
    ///
    /// Returns [`OsdError::Vi`] when the VI session has no configured geometry
    /// or cannot provide its shared ISP device, [`OsdError::AlreadyOpen`] when
    /// another OSD session is open, [`OsdError::InvalidRect`] for a zero
    /// resolution, and [`OsdError::Isp`] when the colour table is rejected.
    pub fn open(pool: IonPool, font: Font, vi: &Vi) -> Result<Self, OsdError> {
        let (main, sub) = vi.channel_geometry()?;
        for resolution in [main, sub] {
            if resolution.width == 0 || resolution.height == 0 {
                return Err(OsdError::InvalidRect);
            }
        }
        let owner = OsdOwner::claim()?;
        let isp = vi.isp_user_param_device().map_err(OsdError::Isp)?;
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
            _owner: owner,
        })
    }

    /// The maximum canvas dimensions for a channel.
    pub fn channel_dims(&self, channel: OsdChannel) -> Resolution {
        let video = match channel {
            OsdChannel::Main => self.main.video,
            OsdChannel::Sub => self.sub.video,
        };
        channel_canvas_max(video, channel)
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
    /// they change, any existing channel context is disabled, fresh ION buffers
    /// are allocated, and the channel MEM attribute is sent. On failure the
    /// new buffers are dropped and the previous canvas is kept; if the MEM send
    /// fails after the disable, the old canvas stays allocated but disabled
    /// until the next draw or enable.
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
        let had_canvas = state.canvas.is_some();
        let mut bitmap = self.pool.alloc(bitmap_size)?;
        bitmap.bytes_mut().fill(0);
        let dma = self.pool.alloc(dma_size)?;
        if had_canvas {
            self.isp
                .set_user_param(&user_param::osd_disabled(channel))
                .map_err(OsdError::Isp)?;
        }
        self.isp
            .set_user_param(&user_param::osd_mem(channel, dma.phys(), dma_size32))
            .map_err(OsdError::Isp)?;
        state.canvas = Some(CanvasBuffers {
            width,
            height,
            bitmap,
            _dma: dma,
        });
        state.x = x;
        state.y = y;
        Ok(())
    }

    /// Draws ASCII glyphs into the channel canvas, each `glyph_height`
    /// pixels tall, then registers the canvas with the ISP.
    ///
    /// Drawing re-enables the channel (`enable = 1`), even if it was disabled.
    /// The one-pixel halo around the drawn cells is reset to the background so
    /// redrawing at the same origin clears stale outlines; removed trailing
    /// cells still need [`Osd::clear`] or space padding.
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
    /// Clearing re-enables the channel (`enable = 1`), even if it was disabled.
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

    /// Enables or disables the channel overlay. Enabling requires a configured
    /// canvas and re-sends its context attribute. Drawing or clearing a channel
    /// re-enables it, so call this with `false` again after any redraw if the
    /// overlay must remain off.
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
