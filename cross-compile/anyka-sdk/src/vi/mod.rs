// SPDX-License-Identifier: GPL-3.0-or-later
//! Video input geometry, buffer layout, and capture sessions.

use std::io;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use thiserror::Error;

use crate::isp::{Isp3dNrRef, IspDiagnostic, IspEffect, IspError, IspSession, SensorCfg};
use crate::sys::ion::{IonBuffer, IonError, IonPool};
use crate::sys::isp::IspDevice;
use crate::sys::v4l2::{
    V4L2_BUF_TYPE_VIDEO_CAPTURE, V4L2_CAP_VIDEO_CAPTURE, V4L2_MEMORY_USERPTR, V4l2Buffer,
    V4l2Device, V4l2Error,
};

mod frame;
pub use frame::ViFrame;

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

/// Width and height in pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Resolution {
    /// Width in pixels.
    pub width: u32,
    /// Height in pixels.
    pub height: u32,
}

/// Crop rectangle in sensor pixel coordinates.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rect {
    /// Left edge in pixels.
    pub left: i32,
    /// Top edge in pixels.
    pub top: i32,
    /// Width in pixels.
    pub width: u32,
    /// Height in pixels.
    pub height: u32,
}

/// Requested crop and main/sub channel geometry.
///
/// [`Vi::set_channel_attr`] aligns widths to 32 pixels and heights to 8,
/// validates bounds against the sensor, and caps the sub channel at 640x480.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ChannelAttr {
    /// Sensor crop rectangle.
    pub crop: Rect,
    /// Main channel dimensions.
    pub main: Resolution,
    /// Sub channel dimensions.
    pub sub: Resolution,
}

/// Errors from opening, configuring, and capturing through the VI device.
#[derive(Debug, Error)]
pub enum ViError {
    /// The V4L2 device could not be opened.
    #[error("video device open failed for {path}: {source}")]
    Open {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    /// A V4L2 ioctl failed.
    #[error("V4L2 {operation} failed: {source}")]
    V4l2 {
        operation: &'static str,
        #[source]
        source: io::Error,
    },
    /// The device does not advertise video-capture capability.
    #[error("video device lacks capture capability: {capabilities:#x}")]
    UnsupportedDevice { capabilities: u32 },
    /// The sensor reported zero or invalid dimensions.
    #[error("invalid sensor resolution {width}x{height}")]
    InvalidSensorResolution { width: u32, height: u32 },
    /// Requested channel geometry failed normalization or bounds checks.
    #[error("invalid channel geometry: {0}")]
    InvalidGeometry(&'static str),
    /// ION buffer allocation failed.
    #[error("ION allocation failed: {0}")]
    Ion(#[from] IonError),
    /// ISP configuration or startup failed.
    #[error("ISP startup failed: {0}")]
    Isp(#[from] IspError),
    /// Capture was requested before `set_channel_attr` succeeded.
    #[error("channel attributes are not configured")]
    NotConfigured,
    /// Channel attributes cannot be changed while capture is active.
    #[error("cannot change channel attributes while capture is active")]
    CaptureActive,
    /// Capture is not active.
    #[error("capture is not active")]
    CaptureInactive,
    /// A previous stop failed; retry it with `capture_off` before reuse.
    #[error("a previous capture stop failed; call capture_off to retry")]
    CleanupRequired,
    /// Caller still holds frame leases.
    #[error("capture frames are still outstanding")]
    FramesOutstanding,
    /// No usable frame arrived before the deadline.
    #[error("frame wait timed out after {0:?}")]
    Timeout(Duration),
    /// A dequeued buffer did not match a queued slot.
    #[error("dequeued buffer index {index} does not match a queued slot")]
    UnexpectedBuffer { index: u32 },
    /// A capture allocation is smaller than the required slot size.
    #[error("capture buffer is too small: need {needed} bytes, got {actual}")]
    BufferTooSmall { needed: usize, actual: usize },
    /// The session mutex was poisoned by a panic.
    #[error("internal lock is poisoned")]
    LockPoisoned,
    /// Another VI session still owns the process-wide capture device.
    #[error("a VI capture session is already open in this process")]
    AlreadyOpen,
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
    // Shipped libplat_vi.so isp_3D_NR_create allocates 3*w*h with a 2*w*h Y
    // plane and w*h/2 U and V planes; the repository C source is a smaller
    // variant. Match the binary the camera actually runs; the committed
    // disassembly is in docs/reference/anyka-codec-deep-dive.md.
    let y_len = pixels * 2;
    let chroma_len = pixels / 2;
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

pub(crate) fn three_d_nr_ref(phys: u32, layout: &ThreeDnrLayout) -> Result<Isp3dNrRef, ViError> {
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

const NUM_SLOTS: usize = 4;
const WARMUP_ON_STREAMON: usize = 4;
const WARMUP_IN_GET: u8 = 3;
const CAPTURE_ON_WARMUP_TIMEOUT: Duration = Duration::from_secs(2);
const POLL_SLICE: Duration = Duration::from_millis(5);
// On ARMv5TE any yield can cost a scheduler quantum (~12 ms), so these are
// polling bounds, not millisecond-latency promises.
const POLL_SLEEP: Duration = Duration::from_millis(1);

pub(crate) trait VideoPort: Send {
    fn querycap(&mut self) -> Result<u32, ViError>;
    fn cropcap_bounds(&mut self) -> Result<(u32, u32), ViError>;
    fn set_crop(&mut self, left: i32, top: i32, width: u32, height: u32) -> Result<(), ViError>;
    fn set_main_format(&mut self, width: u32, height: u32) -> Result<(), ViError>;
    fn set_sub_format(&mut self, width: u32, height: u32) -> Result<(), ViError>;
    fn request_buffers(&mut self, count: u32) -> Result<(), ViError>;
    fn queue_buffer(&mut self, index: u32, userptr: u32, length: u32) -> Result<(), ViError>;
    fn dequeue_buffer(&mut self) -> Result<V4l2Buffer, ViError>;
    fn poll_readable(&mut self, timeout: Duration) -> Result<bool, ViError>;
    fn stream_on(&mut self) -> Result<(), ViError>;
    fn stream_off(&mut self) -> Result<(), ViError>;
}

impl VideoPort for V4l2Device {
    fn querycap(&mut self) -> Result<u32, ViError> {
        V4l2Device::querycap(self).map_err(ViError::from)
    }

    fn cropcap_bounds(&mut self) -> Result<(u32, u32), ViError> {
        V4l2Device::cropcap_bounds(self).map_err(ViError::from)
    }

    fn set_crop(&mut self, left: i32, top: i32, width: u32, height: u32) -> Result<(), ViError> {
        V4l2Device::set_crop(self, left, top, width, height).map_err(ViError::from)
    }

    fn set_main_format(&mut self, width: u32, height: u32) -> Result<(), ViError> {
        V4l2Device::set_format(self, width, height).map_err(ViError::from)
    }

    fn set_sub_format(&mut self, width: u32, height: u32) -> Result<(), ViError> {
        V4l2Device::set_sub_format(self, width, height).map_err(ViError::from)
    }

    fn request_buffers(&mut self, count: u32) -> Result<(), ViError> {
        V4l2Device::request_buffers(self, count).map_err(ViError::from)
    }

    fn queue_buffer(&mut self, index: u32, userptr: u32, length: u32) -> Result<(), ViError> {
        V4l2Device::queue_buffer(self, index, userptr, length).map_err(ViError::from)
    }

    fn dequeue_buffer(&mut self) -> Result<V4l2Buffer, ViError> {
        V4l2Device::dequeue_buffer(self).map_err(ViError::from)
    }

    fn poll_readable(&mut self, timeout: Duration) -> Result<bool, ViError> {
        V4l2Device::poll_readable(self, timeout).map_err(ViError::from)
    }

    fn stream_on(&mut self) -> Result<(), ViError> {
        V4l2Device::stream_on(self).map_err(ViError::from)
    }

    fn stream_off(&mut self) -> Result<(), ViError> {
        V4l2Device::stream_off(self).map_err(ViError::from)
    }
}

pub(crate) trait DmaBuffer: Send + Sync {
    fn phys(&self) -> u32;
    fn userptr(&self) -> Result<u32, ViError>;
    fn byte_len(&self) -> usize;
    fn bytes(&self) -> &[u8];
}

fn userptr_from_address(address: usize) -> Result<u32, ViError> {
    u32::try_from(address)
        .map_err(|_| ViError::InvalidGeometry("capture buffer address exceeds 32 bits"))
}

impl DmaBuffer for IonBuffer {
    fn phys(&self) -> u32 {
        IonBuffer::phys(self)
    }

    fn userptr(&self) -> Result<u32, ViError> {
        userptr_from_address(self.bytes().as_ptr() as usize)
    }

    fn byte_len(&self) -> usize {
        IonBuffer::len(self)
    }

    fn bytes(&self) -> &[u8] {
        IonBuffer::bytes(self)
    }
}

pub(crate) trait BufferAllocator: Send + Sync {
    fn alloc(&self, len: usize) -> Result<Arc<dyn DmaBuffer>, IonError>;
}

pub(crate) struct IonAllocator {
    pool: IonPool,
}

impl IonAllocator {
    pub(crate) fn new(pool: IonPool) -> Self {
        Self { pool }
    }
}

impl BufferAllocator for IonAllocator {
    fn alloc(&self, len: usize) -> Result<Arc<dyn DmaBuffer>, IonError> {
        let buffer: Arc<dyn DmaBuffer> = Arc::new(self.pool.alloc(len)?);
        Ok(buffer)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SlotState {
    Idle,
    Queued,
    Leased,
}

// Field order is drop order: close the V4L2/ISP handles before returning any
// backing DMA buffers to the ION pool. Keep buffers after `video` and `isp`.
struct CaptureState {
    video: Box<dyn VideoPort>,
    isp: IspSession,
    allocator: Arc<dyn BufferAllocator>,
    attr: Option<ChannelAttr>,
    layout: Option<BufferLayout>,
    buffers: Vec<Arc<dyn DmaBuffer>>,
    slots: [SlotState; NUM_SLOTS],
    active: bool,
    cleanup_required: bool,
    closing: bool,
    drop_remaining: u8,
    next_sequence: u64,
    leased_count: usize,
    three_d_nr: Option<Arc<dyn DmaBuffer>>,
    deferred_error: Option<ViError>,
    pending_requeue: Vec<usize>,
    _owner: Option<ViOwner>,
}

impl CaptureState {
    fn take_deferred_error(&mut self) -> Result<(), ViError> {
        match self.deferred_error.take() {
            Some(error) => Err(error),
            None => Ok(()),
        }
    }

    fn begin_call(&mut self) -> Result<(), ViError> {
        self.take_deferred_error()?;
        self.retry_pending_requeue()
    }

    fn retry_pending_requeue(&mut self) -> Result<(), ViError> {
        while let Some(&slot) = self.pending_requeue.last() {
            self.queue_slot(slot)?;
            self.pending_requeue.pop();
        }
        Ok(())
    }

    fn note_lost_slot(&mut self, slot: usize) {
        if let Some(state) = self.slots.get_mut(slot) {
            *state = SlotState::Idle;
            if !self.pending_requeue.contains(&slot) {
                self.pending_requeue.push(slot);
            }
        }
    }

    fn ensure_buffers(&mut self) -> Result<(), ViError> {
        let layout = self.layout.ok_or(ViError::NotConfigured)?;
        if self.buffers.is_empty() {
            let mut buffers: Vec<Arc<dyn DmaBuffer>> = Vec::with_capacity(NUM_SLOTS);
            for _ in 0..NUM_SLOTS {
                let buffer = self.allocator.alloc(layout.slot_len)?;
                if buffer.byte_len() < layout.slot_len {
                    return Err(ViError::BufferTooSmall {
                        needed: layout.slot_len,
                        actual: buffer.byte_len(),
                    });
                }
                buffers.push(buffer);
            }
            self.buffers = buffers;
        } else {
            for buffer in &self.buffers {
                if buffer.byte_len() < layout.slot_len {
                    return Err(ViError::BufferTooSmall {
                        needed: layout.slot_len,
                        actual: buffer.byte_len(),
                    });
                }
            }
        }
        Ok(())
    }

    fn queue_slot(&mut self, slot: usize) -> Result<(), ViError> {
        let index =
            u32::try_from(slot).map_err(|_| ViError::UnexpectedBuffer { index: slot as u32 })?;
        let (userptr, length) = {
            let buffer = self
                .buffers
                .get(slot)
                .ok_or(ViError::UnexpectedBuffer { index })?;
            let length = u32::try_from(buffer.byte_len())
                .map_err(|_| ViError::InvalidGeometry("capture buffer exceeds 32-bit length"))?;
            (buffer.userptr()?, length)
        };
        self.video.queue_buffer(index, userptr, length)?;
        *self
            .slots
            .get_mut(slot)
            .ok_or(ViError::UnexpectedBuffer { index })? = SlotState::Queued;
        Ok(())
    }

    fn validate_buffer(&self, buffer: &V4l2Buffer) -> Result<(), ViError> {
        let index = buffer.index;
        if buffer.kind != V4L2_BUF_TYPE_VIDEO_CAPTURE || buffer.memory != V4L2_MEMORY_USERPTR {
            return Err(ViError::UnexpectedBuffer { index });
        }
        let slot = usize::try_from(index).map_err(|_| ViError::UnexpectedBuffer { index })?;
        let stored = self
            .buffers
            .get(slot)
            .ok_or(ViError::UnexpectedBuffer { index })?;
        if self.slots.get(slot).copied() != Some(SlotState::Queued)
            || buffer.userptr != stored.userptr()?
        {
            return Err(ViError::UnexpectedBuffer { index });
        }
        Ok(())
    }

    fn requeue_buffer(&mut self, buffer: &V4l2Buffer) -> Result<(), ViError> {
        let index = buffer.index;
        let slot = usize::try_from(index).map_err(|_| ViError::UnexpectedBuffer { index })?;
        let (expected_userptr, length) = {
            let stored = self
                .buffers
                .get(slot)
                .ok_or(ViError::UnexpectedBuffer { index })?;
            let length = u32::try_from(stored.byte_len())
                .map_err(|_| ViError::InvalidGeometry("capture buffer exceeds 32-bit length"))?;
            (stored.userptr()?, length)
        };
        if buffer.userptr != expected_userptr {
            return Err(ViError::UnexpectedBuffer { index });
        }
        if let Err(error) = self.video.queue_buffer(index, expected_userptr, length) {
            self.note_lost_slot(slot);
            return Err(error);
        }
        if let Some(state) = self.slots.get_mut(slot) {
            *state = SlotState::Queued;
        }
        Ok(())
    }

    fn dequeue_frame(
        &mut self,
        deadline: Instant,
        timeout: Duration,
        count_sequence: bool,
    ) -> Result<V4l2Buffer, ViError> {
        loop {
            if Instant::now() >= deadline {
                return Err(ViError::Timeout(timeout));
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if let Some(buffer) = self.poll_and_dequeue(remaining)? {
                if count_sequence {
                    self.next_sequence = self.next_sequence.wrapping_add(1);
                }
                return Ok(buffer);
            }
            std::thread::sleep(POLL_SLEEP);
        }
    }

    fn poll_and_dequeue(&mut self, timeout: Duration) -> Result<Option<V4l2Buffer>, ViError> {
        // Some V4L2 kernels report POLLERR when every buffer is leased; wait
        // for a slot release instead of treating that as a driver failure.
        if !self.slots.contains(&SlotState::Queued) {
            return Ok(None);
        }
        let ready = match self.video.poll_readable(timeout) {
            Ok(ready) => ready,
            Err(error) if is_retryable(&error) => return Ok(None),
            Err(error) => return Err(error),
        };
        if !ready {
            return Ok(None);
        }
        let buffer = match self.video.dequeue_buffer() {
            Ok(buffer) => buffer,
            Err(error) if is_retryable(&error) => return Ok(None),
            Err(error) => return Err(error),
        };
        if let Err(error) = self.validate_buffer(&buffer) {
            if let Ok(slot) = usize::try_from(buffer.index)
                && self.slots.get(slot).copied() != Some(SlotState::Leased)
            {
                self.note_lost_slot(slot);
            }
            return Err(error);
        }
        Ok(Some(buffer))
    }

    fn abort_capture(&mut self) {
        // The camera driver rejects REQBUFS(0) with EINVAL; the next capture_on
        // re-requests four buffers, matching the vendor path.
        let was_active = self.active;
        let stop_failed = self.video.stream_off().is_err();
        self.cleanup_required = self.cleanup_required || (was_active && stop_failed);
        self.active = false;
        self.drop_remaining = 0;
        self.slots = [SlotState::Idle; NUM_SLOTS];
        self.pending_requeue.clear();
    }

    fn finalize_close(&mut self) {
        if self.active || self.cleanup_required {
            if self.video.stream_off().is_ok() {
                self.cleanup_required = false;
            }
            self.active = false;
        }
        self.drop_remaining = 0;
        self.slots = [SlotState::Idle; NUM_SLOTS];
        self.pending_requeue.clear();
    }
}

struct ViShared {
    state: Mutex<CaptureState>,
    /// Number of live [`Vi`] handles; the last one to drop closes hardware.
    handles: AtomicUsize,
}

static VI_OWNER: AtomicBool = AtomicBool::new(false);

struct ViOwner;

impl Drop for ViOwner {
    fn drop(&mut self) {
        VI_OWNER.store(false, Ordering::Release);
    }
}

fn claim_vi_owner() -> Result<ViOwner, ViError> {
    VI_OWNER
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .map(|_| ViOwner)
        .map_err(|_| ViError::AlreadyOpen)
}

impl ViShared {
    fn release_slot(&self, slot: usize) {
        let Ok(mut state) = self.state.lock() else {
            return;
        };
        state.leased_count = state.leased_count.saturating_sub(1);
        if state.closing {
            if state.leased_count == 0 {
                state.finalize_close();
            }
            return;
        }
        if state.active {
            match state.queue_slot(slot) {
                Ok(()) => {}
                Err(error) => {
                    state.note_lost_slot(slot);
                    state.deferred_error = Some(error);
                }
            }
        }
    }
}

/// Shared VI capture session for the V4L2 device and ISP.
///
/// Typical call order: [`Vi::open`] -> [`Vi::set_channel_attr`] ->
/// [`Vi::capture_on`] -> [`Vi::get_frame`] -> [`Vi::capture_off`]. Only one
/// session holds the process-wide VI/ISP owner. `Vi` is clonable: clones
/// share the capture state and owner, and hardware closes only when the last
/// clone is dropped. A returned [`ViFrame`] keeps its capture slot leased
/// until the last clone is dropped, at which point the slot is requeued. If a
/// stop fails, later calls report [`ViError::CleanupRequired`] until
/// [`Vi::capture_off`] succeeds.
pub struct Vi {
    shared: Arc<ViShared>,
    diagnostics: Vec<IspDiagnostic>,
}

impl Clone for Vi {
    fn clone(&self) -> Self {
        self.shared.handles.fetch_add(1, Ordering::AcqRel);
        Self {
            shared: Arc::clone(&self.shared),
            diagnostics: self.diagnostics.clone(),
        }
    }
}

impl Vi {
    /// Opens the ISP and V4L2 capture device and claims the process-wide VI owner.
    ///
    /// Clones of `cfg` share its parsed configuration data. Returns
    /// [`ViError::AlreadyOpen`] if another session or its live frame leases
    /// still hold the owner.
    pub fn open(cfg: &SensorCfg, pool: IonPool) -> Result<Self, ViError> {
        let owner = claim_vi_owner()?;
        let (isp, diagnostics) = IspSession::open(cfg)?;
        let device = V4l2Device::open()?;
        let mut video: Box<dyn VideoPort> = Box::new(device);
        let capabilities = video.querycap()?;
        validate_capabilities(capabilities)?;
        let allocator: Arc<dyn BufferAllocator> = Arc::new(IonAllocator::new(pool));
        Ok(Self::from_ready(
            video,
            isp,
            allocator,
            diagnostics,
            Some(owner),
        ))
    }

    /// Queries the sensor cropcap bounds.
    ///
    /// Returns [`ViError::InvalidSensorResolution`] if the driver reports zero
    /// dimensions.
    pub fn sensor_resolution(&self) -> Result<Resolution, ViError> {
        let mut state = self.lock()?;
        state.begin_call()?;
        let (width, height) = state.video.cropcap_bounds()?;
        if width == 0 || height == 0 {
            return Err(ViError::InvalidSensorResolution { width, height });
        }
        Ok(Resolution { width, height })
    }

    /// Returns a handle to the ISP session's shared device for user-parameter
    /// ioctls such as OSD setup.
    pub(crate) fn isp_user_param_device(&self) -> io::Result<IspDevice> {
        let state = self
            .lock()
            .map_err(|_| io::Error::other("VI session lock is poisoned"))?;
        state.isp.user_param_device().ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::Unsupported,
                "VI session has no shared ISP device",
            )
        })
    }

    /// Returns the configured normalized main and sub channel resolutions.
    ///
    /// Requires a successful [`Vi::set_channel_attr`] call; returns
    /// [`ViError::NotConfigured`] before configuration or after a failed
    /// reconfiguration.
    pub(crate) fn channel_geometry(&self) -> Result<(Resolution, Resolution), ViError> {
        let mut state = self.lock()?;
        state.begin_call()?;
        let attr = state.attr.ok_or(ViError::NotConfigured)?;
        Ok((attr.main, attr.sub))
    }

    /// Normalizes and applies crop and main/sub channel geometry.
    ///
    /// Widths align to 32 pixels and heights to 8; bounds are validated against
    /// the sensor, and the sub channel is capped at 640x480. Must be called
    /// while capture is inactive. A request that fails normalization is
    /// rejected before changing the stored configuration; once hardware
    /// configuration starts, the old configuration is cleared so a later
    /// `capture_on` cannot use stale geometry if a later ioctl fails.
    pub fn set_channel_attr(&mut self, attr: ChannelAttr) -> Result<(), ViError> {
        let mut state = self.lock()?;
        state.begin_call()?;
        if state.cleanup_required {
            return Err(ViError::CleanupRequired);
        }
        if state.active {
            return Err(ViError::CaptureActive);
        }
        let (sensor_width, sensor_height) = state.video.cropcap_bounds()?;
        if sensor_width == 0 || sensor_height == 0 {
            return Err(ViError::InvalidSensorResolution {
                width: sensor_width,
                height: sensor_height,
            });
        }
        let sensor = Resolution {
            width: sensor_width,
            height: sensor_height,
        };
        let normalized = attr.normalize(sensor)?;
        state.attr = None;
        state.layout = None;
        if state.three_d_nr.is_none() {
            let layout = three_d_nr_layout();
            let buffer = state.allocator.alloc(layout.bytes)?;
            let reference = three_d_nr_ref(buffer.phys(), &layout)?;
            state.isp.set_3d_nr_ref(&reference)?;
            state.three_d_nr = Some(buffer);
        }
        state.video.set_crop(
            normalized.crop.left,
            normalized.crop.top,
            normalized.crop.width,
            normalized.crop.height,
        )?;
        state
            .video
            .set_main_format(normalized.main.width, normalized.main.height)?;
        state
            .video
            .set_sub_format(normalized.sub.width, normalized.sub.height)?;
        let layout = buffer_layout(normalized.main, normalized.sub, sensor)?;
        state.attr = Some(normalized);
        state.layout = Some(layout);
        Ok(())
    }

    /// Sets sensor flip and mirror through the ISP driver.
    ///
    /// Mirrors the vendor `isp_set_flip_mirror` ioctl and may be called
    /// while capture is active. The vendor also caches the values for its
    /// own re-application logic, which has no SDK getter, so this is
    /// write-only.
    pub fn set_flip_mirror(&mut self, flip: bool, mirror: bool) -> Result<(), ViError> {
        let mut state = self.lock()?;
        state.begin_call()?;
        state.isp.set_flip_mirror(flip, mirror)?;
        Ok(())
    }

    /// Applies an image effect (hue, brightness, saturation, contrast,
    /// sharpness, or WDR) with the vendor's -50..=50 range.
    ///
    /// Mirrors the daemon's ISP effect commands; safe while capture is active.
    pub fn set_isp_effect(&mut self, effect: IspEffect, value: i32) -> Result<(), ViError> {
        let mut state = self.lock()?;
        state.begin_call()?;
        state.isp.set_isp_effect(effect, value)?;
        Ok(())
    }

    /// Switches the ISP to the night (or day) subfile of the sensor config.
    ///
    /// Mirrors the vendor's day/night switch: modules are re-applied (except
    /// MISC), the sharp/WDR/anti-flicker caches refresh from the new module
    /// data, and saved user effects are re-applied. Requires a multi-mode
    /// config for the target mode.
    pub fn set_day_night_mode(&mut self, night: bool) -> Result<(), ViError> {
        let mut state = self.lock()?;
        state.begin_call()?;
        state.isp.set_day_night_mode(night)?;
        Ok(())
    }

    /// Sets the black-level compensation level (0..=100); 0 restores the
    /// pristine profile captured on the first non-neutral call.
    pub fn set_isp_blc(&mut self, level: i32) -> Result<(), ViError> {
        let mut state = self.lock()?;
        state.begin_call()?;
        state.isp.set_isp_blc(level)?;
        Ok(())
    }

    /// Returns the raw black-level attribute bytes, uninterpreted.
    pub fn get_isp_blc(&mut self) -> Result<Vec<u8>, ViError> {
        let mut state = self.lock()?;
        state.begin_call()?;
        Ok(state.isp.get_isp_blc()?)
    }

    /// Sets the white-balance mode: 0 manual, 1 auto.
    pub fn set_isp_wb_type(&mut self, wb_type: u16) -> Result<(), ViError> {
        let mut state = self.lock()?;
        state.begin_call()?;
        state.isp.set_isp_wb_type(wb_type)?;
        Ok(())
    }

    /// Sets the manual white-balance red and blue gains, preserving the green
    /// gain and offsets.
    pub fn set_isp_mwb_gains(&mut self, r_gain: u16, b_gain: u16) -> Result<(), ViError> {
        let mut state = self.lock()?;
        state.begin_call()?;
        state.isp.set_isp_mwb_gains(r_gain, b_gain)?;
        Ok(())
    }

    /// Returns the raw manual-white-balance attribute bytes.
    pub fn get_isp_mwb(&mut self) -> Result<Vec<u8>, ViError> {
        let mut state = self.lock()?;
        state.begin_call()?;
        Ok(state.isp.get_isp_mwb()?)
    }

    /// Sets the power-line frequency (50 or 60 Hz) and recomputes the AE
    /// exposure step unless the loaded profile pinned it.
    pub fn set_isp_power_hz(&mut self, hz: i32) -> Result<(), ViError> {
        let mut state = self.lock()?;
        state.begin_call()?;
        state.isp.set_isp_power_hz(hz)?;
        Ok(())
    }

    /// Returns the current average luminance from the AE run info.
    pub fn isp_ae_luma(&mut self) -> Result<u8, ViError> {
        let mut state = self.lock()?;
        state.begin_call()?;
        Ok(state.isp.isp_ae_luma()?)
    }

    /// Returns the day/night luminance factor (vendor ratio scaled by the
    /// daemon's `raw * 40 / avg_lumi` rule). Unavailable readings error.
    pub fn isp_lum_factor(&mut self) -> Result<i32, ViError> {
        let mut state = self.lock()?;
        state.begin_call()?;
        Ok(state.isp.isp_lum_factor()?)
    }

    /// Returns the raw AE attribute bytes; rejected when no profile is loaded.
    pub fn isp_ae_attr(&mut self) -> Result<Vec<u8>, ViError> {
        let mut state = self.lock()?;
        state.begin_call()?;
        Ok(state.isp.isp_ae_attr()?)
    }

    /// Returns the ten AWB `total_cnt` readings as signed integers.
    pub fn isp_awb_stat(&mut self) -> Result<[i32; 10], ViError> {
        let mut state = self.lock()?;
        state.begin_call()?;
        Ok(state.isp.isp_awb_stat()?)
    }

    /// Returns the raw AE run-info bytes (36 bytes, vendor layout).
    pub fn isp_ae_run_info(&mut self) -> Result<Vec<u8>, ViError> {
        let mut state = self.lock()?;
        state.begin_call()?;
        Ok(state.isp.isp_ae_run_info()?)
    }

    /// Writes the binary style-id file (one byte).
    ///
    /// Takes no capture lock: the file write is independent of the ISP
    /// session, and the daemon treats style changes as config updates that
    /// apply at the next config load.
    pub fn set_isp_style_id(&self, style: i32) -> Result<(), ViError> {
        crate::isp::control::write_style_id(style)?;
        Ok(())
    }

    /// Starts capture with four USERPTR buffers and drops the warmup frames.
    ///
    /// Idempotent while active. Returns [`ViError::CleanupRequired`] when a
    /// previous stop failed; retry [`Vi::capture_off`] first. If setup or
    /// warmup fails, the stream is stopped best-effort and the error returned.
    pub fn capture_on(&mut self) -> Result<(), ViError> {
        let mut state = self.lock()?;
        state.begin_call()?;
        if state.cleanup_required {
            return Err(ViError::CleanupRequired);
        }
        if state.active {
            return Ok(());
        }
        if state.attr.is_none() || state.layout.is_none() {
            return Err(ViError::NotConfigured);
        }
        state.ensure_buffers()?;
        if let Err(error) = state.video.request_buffers(NUM_SLOTS as u32) {
            state.abort_capture();
            return Err(error);
        }
        for slot in 0..NUM_SLOTS {
            if let Err(error) = state.queue_slot(slot) {
                state.abort_capture();
                return Err(error);
            }
        }
        if let Err(error) = state.video.stream_on() {
            state.abort_capture();
            return Err(error);
        }
        state.active = true;
        for _ in 0..WARMUP_ON_STREAMON {
            let deadline = Instant::now()
                .checked_add(CAPTURE_ON_WARMUP_TIMEOUT)
                .ok_or(ViError::InvalidGeometry("warmup deadline overflow"))?;
            let buffer = match state.dequeue_frame(deadline, CAPTURE_ON_WARMUP_TIMEOUT, false) {
                Ok(buffer) => buffer,
                Err(error) => {
                    state.abort_capture();
                    return Err(error);
                }
            };
            if let Err(error) = state.requeue_buffer(&buffer) {
                state.abort_capture();
                return Err(error);
            }
        }
        state.drop_remaining = WARMUP_IN_GET;
        Ok(())
    }

    /// Stops the stream and clears capture state.
    ///
    /// Returns [`ViError::FramesOutstanding`] while any [`ViFrame`] lease exists.
    /// The driver rejects `REQBUFS(0)`, so the next `capture_on` re-requests the
    /// four buffers. If an earlier abort could not stop the stream, this retries
    /// the stop; a pending requeue error is returned only after the stop attempt.
    pub fn capture_off(&mut self) -> Result<(), ViError> {
        let mut state = self.lock()?;
        if state.leased_count > 0 {
            return Err(ViError::FramesOutstanding);
        }
        if state.active || state.cleanup_required {
            // The shipped driver returns EINVAL for REQBUFS(0); the next
            // capture_on re-requests four buffers, as the vendor does. Do not
            // retry pending QBUF operations before stopping the stream.
            if let Err(error) = state.video.stream_off() {
                state.active = false;
                state.cleanup_required = true;
                return Err(error);
            }
            state.active = false;
            state.cleanup_required = false;
            state.drop_remaining = 0;
            state.slots = [SlotState::Idle; NUM_SLOTS];
            state.pending_requeue.clear();
        }
        state.take_deferred_error()
    }

    /// Waits up to `timeout` for the next usable frame.
    ///
    /// Startup and zero-timestamp frames are discarded internally. While all
    /// four slots are leased this waits for a slot release. Returns
    /// [`ViError::CaptureInactive`] if capture is not active and
    /// [`ViError::Timeout`] if no usable frame arrives.
    pub fn get_frame(&mut self, timeout: Duration) -> Result<ViFrame, ViError> {
        let deadline = Instant::now()
            .checked_add(timeout)
            .ok_or(ViError::Timeout(timeout))?;
        loop {
            if Instant::now() >= deadline {
                return Err(ViError::Timeout(timeout));
            }
            let mut state = self.lock()?;
            state.begin_call()?;
            if !state.active {
                return Err(ViError::CaptureInactive);
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            let slice = remaining.min(POLL_SLICE);
            let Some(buffer) = state.poll_and_dequeue(slice)? else {
                drop(state);
                let remaining = deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    return Err(ViError::Timeout(timeout));
                }
                std::thread::sleep(remaining.min(POLL_SLEEP));
                continue;
            };
            state.next_sequence = state.next_sequence.wrapping_add(1);
            if state.drop_remaining > 0 {
                state.drop_remaining -= 1;
                state.requeue_buffer(&buffer)?;
                continue;
            }
            let timestamp = timestamp_ms(buffer.timestamp_sec, buffer.timestamp_usec);
            if timestamp == 0 {
                state.requeue_buffer(&buffer)?;
                continue;
            }
            let index = usize::try_from(buffer.index).map_err(|_| ViError::UnexpectedBuffer {
                index: buffer.index,
            })?;
            let layout = state.layout.ok_or(ViError::NotConfigured)?;
            let frame_buffer =
                state
                    .buffers
                    .get(index)
                    .cloned()
                    .ok_or(ViError::UnexpectedBuffer {
                        index: buffer.index,
                    })?;
            *state
                .slots
                .get_mut(index)
                .ok_or(ViError::UnexpectedBuffer {
                    index: buffer.index,
                })? = SlotState::Leased;
            state.leased_count += 1;
            let sequence = state.next_sequence;
            return Ok(ViFrame::new(
                Arc::clone(&self.shared),
                index,
                frame_buffer,
                layout.main_len,
                layout.sub_len,
                timestamp,
                sequence,
            ));
        }
    }

    /// Returns non-fatal ISP module write failures recorded during startup.
    pub fn isp_diagnostics(&self) -> &[IspDiagnostic] {
        &self.diagnostics
    }

    fn from_ready(
        video: Box<dyn VideoPort>,
        isp: IspSession,
        allocator: Arc<dyn BufferAllocator>,
        diagnostics: Vec<IspDiagnostic>,
        owner: Option<ViOwner>,
    ) -> Self {
        let state = CaptureState {
            video,
            isp,
            allocator,
            attr: None,
            layout: None,
            buffers: Vec::new(),
            slots: [SlotState::Idle; NUM_SLOTS],
            active: false,
            cleanup_required: false,
            closing: false,
            drop_remaining: 0,
            next_sequence: 0,
            leased_count: 0,
            three_d_nr: None,
            deferred_error: None,
            pending_requeue: Vec::new(),
            _owner: owner,
        };
        Self {
            shared: Arc::new(ViShared {
                state: Mutex::new(state),
                handles: AtomicUsize::new(1),
            }),
            diagnostics,
        }
    }

    fn lock(&self) -> Result<MutexGuard<'_, CaptureState>, ViError> {
        self.shared.state.lock().map_err(|_| ViError::LockPoisoned)
    }
}

impl Drop for Vi {
    fn drop(&mut self) {
        if self.shared.handles.fetch_sub(1, Ordering::AcqRel) > 1 {
            return;
        }
        if let Ok(mut state) = self.shared.state.lock() {
            state.closing = true;
            if state.leased_count == 0 {
                state.finalize_close();
            }
        }
    }
}

fn validate_capabilities(capabilities: u32) -> Result<(), ViError> {
    if capabilities & V4L2_CAP_VIDEO_CAPTURE == 0 {
        Err(ViError::UnsupportedDevice { capabilities })
    } else {
        Ok(())
    }
}

fn timestamp_ms(seconds: i32, microseconds: i32) -> u64 {
    if seconds < 0 || microseconds < 0 {
        return 0;
    }
    u64::from(seconds as u32)
        .saturating_mul(1000)
        .saturating_add(u64::from(microseconds as u32) / 1000)
}

fn is_retryable(error: &ViError) -> bool {
    match error {
        ViError::V4l2 { source, .. } => {
            matches!(
                source.raw_os_error(),
                Some(libc::EAGAIN) | Some(libc::EINTR)
            ) || matches!(
                source.kind(),
                io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
            )
        }
        _ => false,
    }
}

#[cfg(test)]
pub(crate) fn open_with_ports(
    cfg: &SensorCfg,
    video: Box<dyn VideoPort>,
    isp: Box<dyn crate::isp::IspPort>,
    allocator: Arc<dyn BufferAllocator>,
) -> Result<Vi, ViError> {
    let (isp, diagnostics) = crate::isp::start(cfg, isp)?;
    Ok(Vi::from_ready(video, isp, allocator, diagnostics, None))
}

#[cfg(test)]
mod tests;
