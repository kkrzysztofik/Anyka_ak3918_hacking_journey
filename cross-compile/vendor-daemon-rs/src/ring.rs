//! Shared-memory frame ring, ported from the C `vd_ring_buffer.h`.
//!
//! The ring is a file-backed `MAP_SHARED` mapping: a 64-byte header followed
//! by 8 slots of 256 KiB each. One process (the daemon) writes frames; one or
//! more consumers read them. Ordering mirrors the C implementation:
//! sequence numbers are only advanced after the frame data is fully visible,
//! and slot states use release/acquire fences.

#[cfg(test)]
mod tests;

use std::fs::{File, OpenOptions};
use std::io::{self, Read};
use std::os::fd::AsRawFd;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{Ordering, fence};
use std::time::{SystemTime, UNIX_EPOCH};

// ---- Layout constants (vd_ring_buffer.h) -----------------------------------

/// Path of the shared-memory ring file.
pub const VD_SHM_PATH: &str = "/tmp/vendor-frame-ring.shm";
/// Magic identifier for shared memory validation ("VDFS").
pub const VD_SHM_MAGIC: u32 = 0x5644_4653;
/// Protocol version; bump on incompatible layout changes.
pub const VD_SHM_VERSION: u32 = 4;
/// Number of slots in the ring buffer.
pub const VD_SHM_SLOT_COUNT: u32 = 8;
/// Size of each slot including its header, in bytes.
pub const VD_SHM_SLOT_SIZE: usize = 256 * 1024;
/// Ring buffer header size in bytes.
pub const VD_SHM_HEADER_SIZE: usize = 64;
/// Per-slot header size in bytes.
pub const VD_SHM_SLOT_HDR_SIZE: usize = 64;
/// Usable data size per slot, in bytes.
pub const VD_SHM_SLOT_DATA_SIZE: usize = VD_SHM_SLOT_SIZE - VD_SHM_SLOT_HDR_SIZE;
/// Total mapping size in bytes.
pub const VD_SHM_TOTAL_SIZE: usize =
    VD_SHM_HEADER_SIZE + VD_SHM_SLOT_COUNT as usize * VD_SHM_SLOT_SIZE;

/// Slot state: empty / never written.
pub const VD_SLOT_EMPTY: u32 = 0;
/// Slot state: producer is copying frame data.
pub const VD_SLOT_WRITING: u32 = 1;
/// Slot state: frame is valid for the consumer.
pub const VD_SLOT_READY: u32 = 2;
/// Slot state: consumer has checked the slot out (lease-based).
pub const VD_SLOT_READING: u32 = 3;

/// Ring flag: the daemon is shutting down.
pub const VD_FLAG_SHUTDOWN: u32 = 1 << 0;
/// Ring flag: a write found the ring full.
pub const VD_FLAG_OVERFLOW: u32 = 1 << 1;

/// Frame type: P-frame.
pub const VD_FRAME_TYPE_P: u32 = 0;
/// Frame type: I-frame.
pub const VD_FRAME_TYPE_I: u32 = 1;
/// Frame type: B-frame.
pub const VD_FRAME_TYPE_B: u32 = 2;
/// Frame type: Pi-frame.
pub const VD_FRAME_TYPE_PI: u32 = 3;

/// Stream ids, shared with the protocol module (audio rides the main ring id).
pub use crate::protocol::{STREAM_AUDIO, STREAM_MAIN, STREAM_SUB};

// ---- Header structs ---------------------------------------------------------

/// Ring buffer header (64 bytes at offset 0).
#[repr(C)]
pub struct RingHeader {
    /// `VD_SHM_MAGIC`.
    pub magic: u32,
    /// `VD_SHM_VERSION`.
    pub version: u32,
    /// Total mapped region size.
    pub total_size: u32,
    /// Number of slots.
    pub slot_count: u32,
    /// Usable data bytes per slot.
    pub slot_data_size: u32,
    /// Monotonically increasing write sequence (daemon).
    pub write_seq: u32,
    /// Monotonically increasing read sequence (consumer).
    pub read_seq: u32,
    /// Shutdown / overflow indicators.
    pub flags: u32,
    /// Total ring-full events.
    pub overflow_count: u32,
    /// P-frame evictions for I-frame priority.
    pub eviction_count: u32,
    /// Frames sent via socket fallback.
    pub socket_fallback_count: u32,
    /// P-frames dropped during overflow.
    pub dropped_count: u32,
    /// Daemon generation counter; re-randomised per create, never 0.
    pub epoch: u32,
    /// Padding to 64 bytes.
    pub _padding: [u8; 12],
}

/// Slot header (64 bytes at slot base + index * slot stride).
#[repr(C)]
pub struct SlotHeader {
    /// `VD_SLOT_*` state.
    pub state: u32,
    /// Actual frame data length.
    pub frame_len: u32,
    /// Frame timestamp in milliseconds.
    pub timestamp_ms: u32,
    /// Alignment padding.
    pub _ts_pad: u32,
    /// Frame sequence number.
    pub seq_no: u32,
    /// `VD_FRAME_TYPE_*`.
    pub frame_type: u32,
    /// `VD_STREAM_*`.
    pub stream_id: u32,
    /// CRC32 of frame data (0 = not computed).
    pub checksum: u32,
    /// `CLOCK_MONOTONIC` at ring write time, microseconds.
    pub wall_clock_us: u64,
    /// Reserved (was inter_frame_us).
    pub _reserved2: u32,
    /// Reserved.
    pub _reserved: u32,
    /// Padding to 64 bytes.
    pub _padding: [u8; 16],
}

const _: () = {
    assert!(std::mem::size_of::<RingHeader>() == 64);
    assert!(std::mem::size_of::<SlotHeader>() == 64);
};

/// One frame to write into the ring.
pub struct RingFrame<'a> {
    /// Frame payload; must be at most `VD_SHM_SLOT_DATA_SIZE` bytes.
    pub data: &'a [u8],
    /// Normalized timestamp in milliseconds.
    pub timestamp_ms: u32,
    /// Frame sequence number.
    pub seq_no: u32,
    /// `VD_FRAME_TYPE_*`.
    pub frame_type: u32,
    /// `VD_STREAM_*`.
    pub stream_id: u32,
}

/// Why a ring write was rejected.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RingWriteError {
    /// The ring held `VD_SHM_SLOT_COUNT` unconsumed frames; OVERFLOW is set.
    Full,
    /// The frame is larger than one slot's data area.
    TooLarge,
    /// The ring was shut down.
    Shutdown,
}

/// Ring creation errors.
#[derive(Debug, thiserror::Error)]
pub enum RingError {
    /// File or mapping I/O failure.
    #[error("ring I/O failure: {0}")]
    Io(#[from] std::io::Error),
}

/// A created shared-memory ring. One `Ring` per path per process; `Drop`
/// unmaps the mapping and unlinks the file.
pub struct Ring {
    base: *mut u8,
    path: PathBuf,
    epoch: u32,
}

// SAFETY: `Ring` owns its mapping exclusively (one `Ring` per path per
// process). Moving it to another thread transfers that exclusive ownership;
// the mapping is process-wide, so the raw pointer stays valid. Concurrent
// access from multiple `Ring` values is not provided (no `Sync`).
unsafe impl Send for Ring {}

impl Ring {
    /// Create (open/truncate/map/initialize) the ring at `path`.
    pub fn create(path: &Path) -> Result<Self, RingError> {
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(path)?;
        file.set_len(VD_SHM_TOTAL_SIZE as u64)?;
        // SAFETY: `file` is open read/write for the whole call and the
        // mapping length matches the file size; the fd may be closed right
        // after because the mapping keeps the file alive independently.
        let base = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                VD_SHM_TOTAL_SIZE,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_SHARED,
                file.as_raw_fd(),
                0,
            )
        };
        if base == libc::MAP_FAILED {
            let err = io::Error::last_os_error();
            let _ = std::fs::remove_file(path);
            return Err(RingError::Io(err));
        }
        let epoch = fresh_epoch();
        // SAFETY: `base` points at a fresh `VD_SHM_TOTAL_SIZE` mapping that
        // this `Ring` owns; the initialization below runs before any reader
        // can observe it, and every offset used is inside the mapping.
        unsafe {
            std::ptr::write_bytes(base as *mut u8, 0, VD_SHM_TOTAL_SIZE);
            let hdr = base as *mut RingHeader;
            (*hdr).magic = VD_SHM_MAGIC;
            (*hdr).version = VD_SHM_VERSION;
            (*hdr).total_size = VD_SHM_TOTAL_SIZE as u32;
            (*hdr).slot_count = VD_SHM_SLOT_COUNT;
            (*hdr).slot_data_size = VD_SHM_SLOT_DATA_SIZE as u32;
            (*hdr).epoch = epoch;
            for index in 0..VD_SHM_SLOT_COUNT as usize {
                (*Self::slot_ptr(base as *mut u8, index)).state = VD_SLOT_EMPTY;
            }
            fence(Ordering::Release);
        }
        Ok(Self {
            base: base as *mut u8,
            path: path.to_path_buf(),
            epoch,
        })
    }

    /// This ring's generation epoch (non-zero).
    pub fn epoch(&self) -> u32 {
        self.epoch
    }

    /// A copy of the ring header.
    pub fn header(&self) -> RingHeader {
        // SAFETY: `self.base` is a live `VD_SHM_TOTAL_SIZE` mapping and the
        // header sits at its start; copy the struct bytes.
        unsafe { (self.base as *const RingHeader).read_unaligned() }
    }

    /// A copy of one slot header, or `None` if the index is out of range.
    pub fn slot(&self, index: usize) -> Option<SlotHeader> {
        if index >= VD_SHM_SLOT_COUNT as usize {
            return None;
        }
        // SAFETY: the index is bounds-checked against `VD_SHM_SLOT_COUNT`, so
        // the slot header lies inside the live mapping.
        unsafe { Some((Self::slot_ptr(self.base, index) as *const SlotHeader).read_unaligned()) }
    }

    /// Write one frame; returns the slot index on success.
    pub fn write(&mut self, frame: &RingFrame<'_>) -> Result<usize, RingWriteError> {
        // C order: the size guard is checked before the shutdown flag.
        if frame.data.len() > VD_SHM_SLOT_DATA_SIZE {
            return Err(RingWriteError::TooLarge);
        }
        // SAFETY: `self.base` is a live mapping owned by this `Ring`; all
        // pointer arithmetic stays inside it, and the sequence/flag fields are
        // only touched through packed-field value accesses (no references).
        let slot_index = unsafe {
            let hdr = self.base as *mut RingHeader;
            if (*hdr).flags & VD_FLAG_SHUTDOWN != 0 {
                return Err(RingWriteError::Shutdown);
            }
            fence(Ordering::Acquire);
            let write_seq = (*hdr).write_seq;
            let read_seq = (*hdr).read_seq;
            if write_seq.wrapping_sub(read_seq) >= VD_SHM_SLOT_COUNT {
                (*hdr).flags |= VD_FLAG_OVERFLOW;
                return Err(RingWriteError::Full);
            }
            let slot_index = (write_seq % VD_SHM_SLOT_COUNT) as usize;
            let slot = Self::slot_ptr(self.base, slot_index);
            (*slot).state = VD_SLOT_WRITING;
            fence(Ordering::Release);
            std::ptr::copy_nonoverlapping(
                frame.data.as_ptr(),
                Self::data_ptr(self.base, slot_index),
                frame.data.len(),
            );
            fence(Ordering::Release);
            (*slot).frame_len = frame.data.len() as u32;
            (*slot).timestamp_ms = frame.timestamp_ms;
            (*slot).seq_no = frame.seq_no;
            (*slot).frame_type = frame.frame_type;
            (*slot).stream_id = frame.stream_id;
            (*slot).checksum = 0;
            (*slot).wall_clock_us = monotonic_wall_us();
            fence(Ordering::Release);
            (*slot).state = VD_SLOT_READY;
            fence(Ordering::Release);
            (*hdr).write_seq = write_seq.wrapping_add(1);
            slot_index
        };
        Ok(slot_index)
    }

    /// Evict the oldest READY P/Pi slot, advancing `read_seq`.
    pub fn evict_oldest_pframe(&mut self) -> Option<usize> {
        // SAFETY: `self.base` is a live mapping owned by this `Ring`; the scan
        // only reads and writes slot headers and the read sequence inside it.
        unsafe {
            let hdr = self.base as *mut RingHeader;
            fence(Ordering::Acquire);
            let read_seq = (*hdr).read_seq;
            let write_seq = (*hdr).write_seq;
            let mut index = read_seq;
            while index < write_seq {
                let slot_index = (index % VD_SHM_SLOT_COUNT) as usize;
                let slot = Self::slot_ptr(self.base, slot_index);
                let frame_type = (*slot).frame_type;
                let state = (*slot).state;
                if (frame_type == VD_FRAME_TYPE_P || frame_type == VD_FRAME_TYPE_PI)
                    && state == VD_SLOT_READY
                {
                    (*slot).state = VD_SLOT_EMPTY;
                    fence(Ordering::Release);
                    (*hdr).read_seq = read_seq.wrapping_add(1);
                    return Some(slot_index);
                }
                index = index.wrapping_add(1);
            }
            None
        }
    }

    /// Clear sequences/flags/counters/slot states; keep geometry and epoch.
    pub fn reset(&mut self) {
        // SAFETY: `self.base` is a live mapping owned by this `Ring`; the reset
        // only clears sequence, flag, counter and slot-state fields.
        unsafe {
            let hdr = self.base as *mut RingHeader;
            (*hdr).write_seq = 0;
            (*hdr).read_seq = 0;
            (*hdr).flags = 0;
            (*hdr).overflow_count = 0;
            (*hdr).eviction_count = 0;
            (*hdr).socket_fallback_count = 0;
            (*hdr).dropped_count = 0;
            for index in 0..VD_SHM_SLOT_COUNT as usize {
                (*Self::slot_ptr(self.base, index)).state = VD_SLOT_EMPTY;
            }
            fence(Ordering::Release);
        }
    }

    /// Set the SHUTDOWN flag.
    pub fn shutdown(&mut self) {
        // SAFETY: `self.base` is a live mapping owned by this `Ring`; only the
        // flags field is touched.
        unsafe {
            let hdr = self.base as *mut RingHeader;
            let flags = (*hdr).flags;
            (*hdr).flags = flags | VD_FLAG_SHUTDOWN;
            fence(Ordering::Release);
        }
    }

    /// Whether the SHUTDOWN flag is set.
    pub fn is_shutdown(&self) -> bool {
        // SAFETY: `self.base` is a live mapping; the header sits at its start.
        unsafe {
            let hdr = self.base as *const RingHeader;
            (*hdr).flags & VD_FLAG_SHUTDOWN != 0
        }
    }

    /// Pointer to the header of slot `index`, inside the live mapping.
    fn slot_ptr(base: *mut u8, index: usize) -> *mut SlotHeader {
        // SAFETY: callers guarantee `index < VD_SHM_SLOT_COUNT` and `base` is a
        // live `VD_SHM_TOTAL_SIZE` mapping, so the offset stays in bounds.
        unsafe { base.add(VD_SHM_HEADER_SIZE + index * VD_SHM_SLOT_SIZE) as *mut SlotHeader }
    }

    /// Pointer to the data area of slot `index`, inside the live mapping.
    fn data_ptr(base: *mut u8, index: usize) -> *mut u8 {
        // SAFETY: same contract as `slot_ptr`; the data area starts right
        // after the 64-byte slot header and stays inside the mapping.
        unsafe { base.add(VD_SHM_HEADER_SIZE + index * VD_SHM_SLOT_SIZE + VD_SHM_SLOT_HDR_SIZE) }
    }
}

impl Drop for Ring {
    fn drop(&mut self) {
        // SAFETY: `self.base` is a mapping created by `Ring::create` with
        // `VD_SHM_TOTAL_SIZE` bytes, unmapped exactly once here.
        unsafe {
            libc::munmap(self.base as *mut libc::c_void, VD_SHM_TOTAL_SIZE);
        }
        // Best-effort unlink; an already-removed file is not an error.
        let _ = std::fs::remove_file(&self.path);
    }
}

/// A fresh non-zero epoch from `/dev/urandom`, with a PID/clock fallback.
fn fresh_epoch() -> u32 {
    if let Ok(mut file) = File::open("/dev/urandom") {
        let mut buf = [0u8; 4];
        for _ in 0..64 {
            if file.read_exact(&mut buf).is_err() {
                break;
            }
            let epoch = u32::from_le_bytes(buf);
            if epoch != 0 {
                return epoch;
            }
        }
    }
    // Degraded fallback (C does the same): mix PID and clock nanoseconds.
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0);
    let mut epoch = (std::process::id() as u64).wrapping_mul(2_654_435_761) ^ now;
    epoch = epoch.rotate_left(16);
    let mut epoch = epoch as u32;
    if epoch == 0 {
        epoch = 1;
    }
    epoch
}

/// `CLOCK_MONOTONIC` wall time in microseconds (0 if unavailable).
fn monotonic_wall_us() -> u64 {
    let mut ts = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: `clock_gettime` writes through the valid stack pointer given.
    if unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts) } == 0 {
        ts.tv_sec as u64 * 1_000_000 + ts.tv_nsec as u64 / 1_000
    } else {
        0
    }
}
