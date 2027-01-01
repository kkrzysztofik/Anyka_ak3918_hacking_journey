// SPDX-License-Identifier: GPL-3.0-or-later
//! Video input geometry, buffer layout, and capture sessions.

use std::io;
use std::path::PathBuf;
use std::time::Duration;

use thiserror::Error;

use crate::isp::{Isp3dNrRef, IspError};
use crate::sys::ion::IonError;
use crate::sys::v4l2::V4l2Error;

const WIDTH_ALIGN: u32 = 32;
const HEIGHT_ALIGN: u32 = 8;
const MAIN_MIN_WIDTH: u32 = 640;
const MAIN_MAX_WIDTH: u32 = 1280;
const MAIN_MIN_HEIGHT: u32 = 480;
const MAIN_MAX_HEIGHT: u32 = 960;
const SUB_MIN_WIDTH: u32 = 18;
const SUB_MAX_WIDTH: u32 = 640;
const SUB_MIN_HEIGHT: u32 = 18;
const SUB_MAX_HEIGHT: u32 = 480;
const SUB_ALLOC_FLOOR_WIDTH: u32 = 640;
const SUB_ALLOC_FLOOR_HEIGHT: u32 = 480;
const MD_DIMENSION_H_MAX: usize = 32;
const MD_DIMENSION_V_MAX: usize = 24;
const MD_ENTRY_BYTES: usize = 2;
const BUFFER_RESERVE_BYTES: usize = 128;
const SLOT_ALIGN: usize = 4096;
const THREE_D_NR_WIDTH: usize = 1280;
const THREE_D_NR_HEIGHT: usize = 960;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Resolution {
    pub width: u32,
    pub height: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rect {
    pub left: i32,
    pub top: i32,
    pub width: u32,
    pub height: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ChannelAttr {
    pub crop: Rect,
    pub main: Resolution,
    pub sub: Resolution,
}

#[derive(Debug, Error)]
pub enum ViError {
    #[error("video device open failed for {path}: {source}")]
    Open {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("V4L2 {operation} failed: {source}")]
    V4l2 {
        operation: &'static str,
        #[source]
        source: io::Error,
    },
    #[error("video device lacks capture capability: {capabilities:#x}")]
    UnsupportedDevice { capabilities: u32 },
    #[error("invalid sensor resolution {width}x{height}")]
    InvalidSensorResolution { width: u32, height: u32 },
    #[error("invalid channel geometry: {0}")]
    InvalidGeometry(&'static str),
    #[error("ION allocation failed: {0}")]
    Ion(#[from] IonError),
    #[error("ISP startup failed: {0}")]
    Isp(#[from] IspError),
    #[error("channel attributes are not configured")]
    NotConfigured,
    #[error("cannot change channel attributes while capture is active")]
    CaptureActive,
    #[error("capture is not active")]
    CaptureInactive,
    #[error("capture frames are still outstanding")]
    FramesOutstanding,
    #[error("frame wait timed out after {0:?}")]
    Timeout(Duration),
    #[error("dequeued buffer index {index} does not match a queued slot")]
    UnexpectedBuffer { index: u32 },
    #[error("capture buffer is too small: need {needed} bytes, got {actual}")]
    BufferTooSmall { needed: usize, actual: usize },
    #[error("internal lock is poisoned")]
    LockPoisoned,
}

impl From<V4l2Error> for ViError {
    fn from(error: V4l2Error) -> Self {
        match error {
            V4l2Error::Open { path, source } => Self::Open { path, source },
            V4l2Error::Ioctl { operation, source } => Self::V4l2 { operation, source },
        }
    }
}

impl ChannelAttr {
    pub(crate) fn normalize(self, sensor: Resolution) -> Result<Self, ViError> {
        let main = Resolution {
            width: align_up_u32(self.main.width, WIDTH_ALIGN)?,
            height: align_up_u32(self.main.height, HEIGHT_ALIGN)?,
        };
        let sub = Resolution {
            width: align_up_u32(self.sub.width, WIDTH_ALIGN)?,
            height: align_up_u32(self.sub.height, HEIGHT_ALIGN)?,
        };
        let crop = Rect {
            left: self.crop.left,
            top: self.crop.top,
            width: align_up_u32(self.crop.width, WIDTH_ALIGN)?,
            height: align_up_u32(self.crop.height, HEIGHT_ALIGN)?,
        };

        if main.width < MAIN_MIN_WIDTH || main.width > sensor.width.min(MAIN_MAX_WIDTH) {
            return Err(ViError::InvalidGeometry("main width out of range"));
        }
        if main.height < MAIN_MIN_HEIGHT || main.height > sensor.height.min(MAIN_MAX_HEIGHT) {
            return Err(ViError::InvalidGeometry("main height out of range"));
        }
        if !(SUB_MIN_WIDTH..=SUB_MAX_WIDTH).contains(&sub.width) {
            return Err(ViError::InvalidGeometry("sub width out of range"));
        }
        if !(SUB_MIN_HEIGHT..=SUB_MAX_HEIGHT).contains(&sub.height) {
            return Err(ViError::InvalidGeometry("sub height out of range"));
        }
        if sub.width > main.width || sub.height > main.height {
            return Err(ViError::InvalidGeometry("sub exceeds main"));
        }
        if crop.left < 0 || crop.top < 0 {
            return Err(ViError::InvalidGeometry("crop origin is negative"));
        }
        if crop.width == 0 || crop.height == 0 {
            return Err(ViError::InvalidGeometry("crop has zero size"));
        }
        let left = u32::try_from(crop.left)
            .map_err(|_| ViError::InvalidGeometry("crop left out of range"))?;
        let top = u32::try_from(crop.top)
            .map_err(|_| ViError::InvalidGeometry("crop top out of range"))?;
        let right = left
            .checked_add(crop.width)
            .ok_or(ViError::InvalidGeometry("crop width overflows"))?;
        let bottom = top
            .checked_add(crop.height)
            .ok_or(ViError::InvalidGeometry("crop height overflows"))?;
        if right > sensor.width {
            return Err(ViError::InvalidGeometry("crop exceeds sensor width"));
        }
        if bottom > sensor.height {
            return Err(ViError::InvalidGeometry("crop exceeds sensor height"));
        }
        Ok(Self { crop, main, sub })
    }
}

fn align_up_u32(value: u32, align: u32) -> Result<u32, ViError> {
    if align == 0 || !align.is_power_of_two() {
        return Err(ViError::InvalidGeometry("invalid alignment"));
    }
    let mask = align - 1;
    value
        .checked_add(mask)
        .map(|rounded| rounded & !mask)
        .ok_or(ViError::InvalidGeometry("alignment overflow"))
}

fn align_up_usize(value: usize, align: usize) -> Result<usize, ViError> {
    if align == 0 || !align.is_power_of_two() {
        return Err(ViError::InvalidGeometry("invalid alignment"));
    }
    let mask = align - 1;
    value
        .checked_add(mask)
        .map(|rounded| rounded & !mask)
        .ok_or(ViError::InvalidGeometry("alignment overflow"))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct BufferLayout {
    pub(crate) main_len: usize,
    pub(crate) sub_len: usize,
    pub(crate) slot_len: usize,
}

pub(crate) fn buffer_layout(
    main: Resolution,
    sub: Resolution,
    sensor: Resolution,
) -> Result<BufferLayout, ViError> {
    let main_len = channel_len(main.width, main.height)?;
    let sub_len = channel_len(sub.width, sub.height)?;
    let main_cap = channel_len(sensor.width, sensor.height)?;
    let alloc_w = sub.width.max(SUB_ALLOC_FLOOR_WIDTH);
    let alloc_h = sub.height.max(SUB_ALLOC_FLOOR_HEIGHT);
    let alloc_sub = channel_len(alloc_w, alloc_h)?;
    let ch3 = alloc_sub;
    let md_bytes = MD_DIMENSION_H_MAX * MD_DIMENSION_V_MAX * MD_ENTRY_BYTES;
    let total = main_cap
        .checked_add(alloc_sub)
        .and_then(|value| value.checked_add(ch3))
        .and_then(|value| value.checked_add(md_bytes))
        .and_then(|value| value.checked_add(BUFFER_RESERVE_BYTES))
        .ok_or(ViError::InvalidGeometry("capture slot size overflows"))?;
    let slot_len = align_up_usize(total, SLOT_ALIGN)?;
    Ok(BufferLayout {
        main_len,
        sub_len,
        slot_len,
    })
}

fn channel_len(width: u32, height: u32) -> Result<usize, ViError> {
    let pixels = u64::from(width)
        .checked_mul(u64::from(height))
        .ok_or(ViError::InvalidGeometry("channel size overflows"))?;
    let bytes = pixels
        .checked_mul(3)
        .ok_or(ViError::InvalidGeometry("channel size overflows"))?
        / 2;
    usize::try_from(bytes)
        .map_err(|_| ViError::InvalidGeometry("channel size exceeds address space"))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ThreeDnrLayout {
    pub(crate) bytes: usize,
    pub(crate) y_offset: usize,
    pub(crate) y_len: usize,
    pub(crate) u_offset: usize,
    pub(crate) u_len: usize,
    pub(crate) v_offset: usize,
    pub(crate) v_len: usize,
}

pub(crate) fn three_d_nr_layout() -> ThreeDnrLayout {
    let pixels = THREE_D_NR_WIDTH * THREE_D_NR_HEIGHT;
    let y_len = pixels * 3 / 2;
    let chroma_len = pixels / 4 * 3 / 2;
    let u_offset = y_len;
    let v_offset = u_offset + chroma_len;
    ThreeDnrLayout {
        bytes: v_offset + chroma_len,
        y_offset: 0,
        y_len,
        u_offset,
        u_len: chroma_len,
        v_offset,
        v_len: chroma_len,
    }
}

pub(crate) fn three_d_nr_ref(
    phys: u32,
    layout: &ThreeDnrLayout,
) -> Result<Isp3dNrRef, ViError> {
    Ok(Isp3dNrRef {
        y_addr: add_offset(phys, layout.y_offset)?,
        y_size: u32_len(layout.y_len)?,
        u_addr: add_offset(phys, layout.u_offset)?,
        u_size: u32_len(layout.u_len)?,
        v_addr: add_offset(phys, layout.v_offset)?,
        v_size: u32_len(layout.v_len)?,
    })
}

fn add_offset(base: u32, offset: usize) -> Result<u32, ViError> {
    let offset = u32::try_from(offset)
        .map_err(|_| ViError::InvalidGeometry("3D-NR offset exceeds 32 bits"))?;
    base.checked_add(offset)
        .ok_or(ViError::InvalidGeometry("3D-NR address overflows"))
}

fn u32_len(len: usize) -> Result<u32, ViError> {
    u32::try_from(len).map_err(|_| ViError::InvalidGeometry("3D-NR size exceeds 32 bits"))
}

#[cfg(test)]
mod tests;
