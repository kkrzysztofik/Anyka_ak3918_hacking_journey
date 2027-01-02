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
use std::sync::atomic::{AtomicU32, Ordering, fence};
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
    /// Another live `Ring` in this or another process owns the same path.
    #[error("ring path is already owned by another live Ring")]
    AlreadyOpen,
}

/// A created shared-memory ring. One `Ring` per path per process; `Drop`
/// unmaps the mapping and unlinks the file.
pub struct Ring {
    base: *mut u8,
    path: PathBuf,
    epoch: u32,
    cleanup_on_drop: bool,
    _file: File,
}

// SAFETY: `Ring` owns its mapping exclusively (one `Ring` per path per
// process). Moving it to another thread transfers that exclusive ownership;
// the mapping is process-wide, so the raw pointer stays valid. Concurrent
// access from multiple `Ring` values is not provided (no `Sync`).
unsafe impl Send for Ring {}

/// View one aligned `u32` field of the shared mapping as an atomic.
///
/// # Safety
/// `ptr` must point at a live, 4-byte-aligned `u32` inside this ring's
/// mapping, and every concurrent access to that field must go through the
/// same atomic view.
unsafe fn atomic_u32<'a>(ptr: *mut u32) -> &'a AtomicU32 {
    // SAFETY: the caller guarantees alignment, liveness, and exclusive use of
    // this atomic view for the field; `AtomicU32` has `u32`'s layout.
    unsafe { &*ptr.cast::<AtomicU32>() }
}

impl Ring {
    /// Create (open/size/map/initialize) the ring at `path`.
    pub fn create(path: &Path) -> Result<Self, RingError> {
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .open(path)?;
        // SAFETY: `file` is a valid open descriptor for the whole call, and
        // LOCK_NB makes the exclusive ownership check non-blocking.
        if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
            let err = io::Error::last_os_error();
            if err.kind() == io::ErrorKind::WouldBlock {
                return Err(RingError::AlreadyOpen);
            }
            return Err(RingError::Io(err));
        }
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
            cleanup_on_drop: true,
            _file: file,
        })
    }

    /// This ring's generation epoch (non-zero).
    pub fn epoch(&self) -> u32 {
        self.epoch
    }

    /// A copy of the ring header.
    pub fn header(&self) -> RingHeader {
        // SAFETY: `self.base` is a live `VD_SHM_TOTAL_SIZE` mapping and every
        // field is read at its C offset. Mutable fields are read atomically;
        // immutable fields and padding are read volatile.
        unsafe {
            let hdr = self.base as *mut RingHeader;
            RingHeader {
                magic: std::ptr::read_volatile(std::ptr::addr_of!((*hdr).magic)),
                version: std::ptr::read_volatile(std::ptr::addr_of!((*hdr).version)),
                total_size: std::ptr::read_volatile(std::ptr::addr_of!((*hdr).total_size)),
                slot_count: std::ptr::read_volatile(std::ptr::addr_of!((*hdr).slot_count)),
                slot_data_size: std::ptr::read_volatile(std::ptr::addr_of!((*hdr).slot_data_size)),
                write_seq: atomic_u32(std::ptr::addr_of_mut!((*hdr).write_seq))
                    .load(Ordering::Acquire),
                read_seq: atomic_u32(std::ptr::addr_of_mut!((*hdr).read_seq))
                    .load(Ordering::Acquire),
                flags: atomic_u32(std::ptr::addr_of_mut!((*hdr).flags)).load(Ordering::Acquire),
                overflow_count: atomic_u32(std::ptr::addr_of_mut!((*hdr).overflow_count))
                    .load(Ordering::Relaxed),
                eviction_count: atomic_u32(std::ptr::addr_of_mut!((*hdr).eviction_count))
                    .load(Ordering::Relaxed),
                socket_fallback_count: atomic_u32(std::ptr::addr_of_mut!(
                    (*hdr).socket_fallback_count
                ))
                .load(Ordering::Relaxed),
                dropped_count: atomic_u32(std::ptr::addr_of_mut!((*hdr).dropped_count))
                    .load(Ordering::Relaxed),
                epoch: std::ptr::read_volatile(std::ptr::addr_of!((*hdr).epoch)),
                _padding: std::ptr::read_volatile(std::ptr::addr_of!((*hdr)._padding)),
            }
        }
    }

    /// A copy of one slot header, or `None` if the index is out of range.
    pub fn slot(&self, index: usize) -> Option<SlotHeader> {
        if index >= VD_SHM_SLOT_COUNT as usize {
            return None;
        }
        // SAFETY: the index is bounds-checked against `VD_SHM_SLOT_COUNT`, so
        // the slot header lies inside the live mapping. `state` is read
        // atomically; the other fields are written volatile by the producer.
        unsafe {
            let slot = Self::slot_ptr(self.base, index);
            Some(SlotHeader {
                state: atomic_u32(std::ptr::addr_of_mut!((*slot).state)).load(Ordering::Acquire),
                frame_len: std::ptr::read_volatile(std::ptr::addr_of!((*slot).frame_len)),
                timestamp_ms: std::ptr::read_volatile(std::ptr::addr_of!((*slot).timestamp_ms)),
                _ts_pad: std::ptr::read_volatile(std::ptr::addr_of!((*slot)._ts_pad)),
                seq_no: std::ptr::read_volatile(std::ptr::addr_of!((*slot).seq_no)),
                frame_type: std::ptr::read_volatile(std::ptr::addr_of!((*slot).frame_type)),
                stream_id: std::ptr::read_volatile(std::ptr::addr_of!((*slot).stream_id)),
                checksum: std::ptr::read_volatile(std::ptr::addr_of!((*slot).checksum)),
                wall_clock_us: std::ptr::read_volatile(std::ptr::addr_of!((*slot).wall_clock_us)),
                _reserved2: std::ptr::read_volatile(std::ptr::addr_of!((*slot)._reserved2)),
                _reserved: std::ptr::read_volatile(std::ptr::addr_of!((*slot)._reserved)),
                _padding: std::ptr::read_volatile(std::ptr::addr_of!((*slot)._padding)),
            })
        }
    }

    /// Write one frame; returns the slot index on success.
    pub fn write(&mut self, frame: &RingFrame<'_>) -> Result<usize, RingWriteError> {
        // C order: the size guard is checked before the shutdown flag.
        if frame.data.len() > VD_SHM_SLOT_DATA_SIZE {
            return Err(RingWriteError::TooLarge);
        }
        // SAFETY: `self.base` is a live mapping owned by this `Ring`; all
        // pointer arithmetic stays inside it. Shared header/state fields use
        // atomics; the copied slot metadata uses volatile writes so the
        // consumer and a concurrently resetting daemon cannot fold them.
        let slot_index = unsafe {
            let hdr = self.base as *mut RingHeader;
            let flags = atomic_u32(std::ptr::addr_of_mut!((*hdr).flags));
            if flags.load(Ordering::Acquire) & VD_FLAG_SHUTDOWN != 0 {
                return Err(RingWriteError::Shutdown);
            }
            let write_seq = atomic_u32(std::ptr::addr_of_mut!((*hdr).write_seq));
            let read_seq = atomic_u32(std::ptr::addr_of_mut!((*hdr).read_seq));
            let write_seq_now = write_seq.load(Ordering::Acquire);
            let read_seq_now = read_seq.load(Ordering::Acquire);
            if write_seq_now.wrapping_sub(read_seq_now) >= VD_SHM_SLOT_COUNT {
                flags.fetch_or(VD_FLAG_OVERFLOW, Ordering::Release);
                return Err(RingWriteError::Full);
            }
            let slot_index = (write_seq_now % VD_SHM_SLOT_COUNT) as usize;
            let slot = Self::slot_ptr(self.base, slot_index);
            let state = atomic_u32(std::ptr::addr_of_mut!((*slot).state));
            // Claim the destination without overwriting a slot a consumer
            // currently leases. READY is still overwritable here, matching C's
            // circular reuse; READING is not.
            let mut current = state.load(Ordering::Acquire);
            loop {
                if current != VD_SLOT_EMPTY && current != VD_SLOT_READY {
                    flags.fetch_or(VD_FLAG_OVERFLOW, Ordering::Release);
                    return Err(RingWriteError::Full);
                }
                match state.compare_exchange(
                    current,
                    VD_SLOT_WRITING,
                    Ordering::AcqRel,
                    Ordering::Acquire,
                ) {
                    Ok(_) => break,
                    Err(actual) => current = actual,
                }
            }
            std::ptr::copy_nonoverlapping(
                frame.data.as_ptr(),
                Self::data_ptr(self.base, slot_index),
                frame.data.len(),
            );
            fence(Ordering::Release);
            std::ptr::write_volatile(
                std::ptr::addr_of_mut!((*slot).frame_len),
                frame.data.len() as u32,
            );
            std::ptr::write_volatile(
                std::ptr::addr_of_mut!((*slot).timestamp_ms),
                frame.timestamp_ms,
            );
            std::ptr::write_volatile(std::ptr::addr_of_mut!((*slot).seq_no), frame.seq_no);
            std::ptr::write_volatile(std::ptr::addr_of_mut!((*slot).frame_type), frame.frame_type);
            std::ptr::write_volatile(std::ptr::addr_of_mut!((*slot).stream_id), frame.stream_id);
            std::ptr::write_volatile(std::ptr::addr_of_mut!((*slot).checksum), 0);
            std::ptr::write_volatile(
                std::ptr::addr_of_mut!((*slot).wall_clock_us),
                monotonic_wall_us(),
            );
            state.store(VD_SLOT_READY, Ordering::Release);
            write_seq.fetch_add(1, Ordering::Release);
            slot_index
        };
        Ok(slot_index)
    }

    /// Evict the oldest READY P/Pi slot, advancing `read_seq`.
    pub fn evict_oldest_pframe(&mut self) -> Option<usize> {
        // SAFETY: `self.base` is a live mapping owned by this `Ring`; the scan
        // only touches slot headers and the read sequence inside it. A slot is
        // cleared only if a CAS still sees it READY, and read_seq advances by
        // one relative to the live value so a concurrent consumer release is
        // never lost.
        unsafe {
            let hdr = self.base as *mut RingHeader;
            let read_seq = atomic_u32(std::ptr::addr_of_mut!((*hdr).read_seq));
            let write_seq = atomic_u32(std::ptr::addr_of_mut!((*hdr).write_seq));
            let write_seq_now = write_seq.load(Ordering::Acquire);
            let read_start = read_seq.load(Ordering::Acquire);
            let span = write_seq_now.wrapping_sub(read_start);
            let mut offset = 0u32;
            while offset < span {
                let index = read_start.wrapping_add(offset);
                let slot_index = (index % VD_SHM_SLOT_COUNT) as usize;
                let slot = Self::slot_ptr(self.base, slot_index);
                let state = atomic_u32(std::ptr::addr_of_mut!((*slot).state));
                if state.load(Ordering::Acquire) == VD_SLOT_READY {
                    let frame_type =
                        std::ptr::read_volatile(std::ptr::addr_of!((*slot).frame_type));
                    if (frame_type == VD_FRAME_TYPE_P || frame_type == VD_FRAME_TYPE_PI)
                        && state
                            .compare_exchange(
                                VD_SLOT_READY,
                                VD_SLOT_EMPTY,
                                Ordering::AcqRel,
                                Ordering::Acquire,
                            )
                            .is_ok()
                    {
                        read_seq.fetch_add(1, Ordering::AcqRel);
                        return Some(slot_index);
                    }
                }
                offset = offset.wrapping_add(1);
            }
            None
        }
    }

    /// Record one ring-full event (C `overflow_count++` on a refused write).
    pub fn note_overflow(&mut self) {
        // SAFETY: `self.base` is a live mapping owned by this `Ring`; the
        // counter sits at its C offset and is only ever mutated through this
        // atomic view, matching `header()` and `reset()`.
        unsafe {
            let hdr = self.base as *mut RingHeader;
            atomic_u32(std::ptr::addr_of_mut!((*hdr).overflow_count))
                .fetch_add(1, Ordering::Relaxed);
        }
    }

    /// Record one P-frame eviction made for I-frame priority
    /// (C `eviction_count++`).
    pub fn note_eviction(&mut self) {
        // SAFETY: `self.base` is a live mapping owned by this `Ring`; the
        // counter sits at its C offset and is only ever mutated through this
        // atomic view, matching `header()` and `reset()`.
        unsafe {
            let hdr = self.base as *mut RingHeader;
            atomic_u32(std::ptr::addr_of_mut!((*hdr).eviction_count))
                .fetch_add(1, Ordering::Relaxed);
        }
    }

    /// Record one frame dropped during overflow (C `dropped_count++`).
    pub fn note_dropped(&mut self) {
        // SAFETY: `self.base` is a live mapping owned by this `Ring`; the
        // counter sits at its C offset and is only ever mutated through this
        // atomic view, matching `header()` and `reset()`.
        unsafe {
            let hdr = self.base as *mut RingHeader;
            atomic_u32(std::ptr::addr_of_mut!((*hdr).dropped_count))
                .fetch_add(1, Ordering::Relaxed);
        }
    }

    /// Clear sequences/flags/counters/slot states; keep geometry and epoch.
    ///
    /// The caller must ensure consumers are quiescent (no leased `READING`
    /// slots and no frames being published). C calls this only from the
    /// push-start path before a new push session publishes frames; the wire
    /// protocol has no cross-process reader lock.
    pub fn reset(&mut self) {
        // SAFETY: `self.base` is a live mapping owned by this `Ring`; the reset
        // only clears sequence, flag, counter and slot-state fields through
        // their atomic views.
        unsafe {
            let hdr = self.base as *mut RingHeader;
            atomic_u32(std::ptr::addr_of_mut!((*hdr).write_seq)).store(0, Ordering::Release);
            atomic_u32(std::ptr::addr_of_mut!((*hdr).read_seq)).store(0, Ordering::Release);
            atomic_u32(std::ptr::addr_of_mut!((*hdr).flags)).store(0, Ordering::Release);
            atomic_u32(std::ptr::addr_of_mut!((*hdr).overflow_count)).store(0, Ordering::Relaxed);
            atomic_u32(std::ptr::addr_of_mut!((*hdr).eviction_count)).store(0, Ordering::Relaxed);
            atomic_u32(std::ptr::addr_of_mut!((*hdr).socket_fallback_count))
                .store(0, Ordering::Relaxed);
            atomic_u32(std::ptr::addr_of_mut!((*hdr).dropped_count)).store(0, Ordering::Relaxed);
            for index in 0..VD_SHM_SLOT_COUNT as usize {
                let slot = Self::slot_ptr(self.base, index);
                atomic_u32(std::ptr::addr_of_mut!((*slot).state))
                    .store(VD_SLOT_EMPTY, Ordering::Release);
            }
            fence(Ordering::Release);
        }
    }

    /// Set the SHUTDOWN flag.
    pub fn shutdown(&mut self) {
        // SAFETY: `self.base` is a live mapping owned by this `Ring`; only the
        // flags field is touched, through its atomic view.
        unsafe {
            let hdr = self.base as *mut RingHeader;
            atomic_u32(std::ptr::addr_of_mut!((*hdr).flags))
                .fetch_or(VD_FLAG_SHUTDOWN, Ordering::Release);
        }
    }

    /// Whether the SHUTDOWN flag is set.
    pub fn is_shutdown(&self) -> bool {
        // SAFETY: `self.base` is a live mapping; the header sits at its start.
        unsafe {
            let hdr = self.base as *mut RingHeader;
            atomic_u32(std::ptr::addr_of_mut!((*hdr).flags)).load(Ordering::Acquire)
                & VD_FLAG_SHUTDOWN
                != 0
        }
    }

    /// Consume the ring without unmapping or unlinking its file.
    ///
    /// Intended for the daemon's wedged-worker path: if a worker may still
    /// write through the mapping, the process must exit without `Drop`
    /// unmapping it. The next daemon generation recreates the file.
    pub fn leak(mut self) {
        self.cleanup_on_drop = false;
    }

    /// Force a slot state for tests that exercise consumer lease races.
    #[cfg(test)]
    fn set_slot_state_for_test(&self, index: usize, state: u32) {
        assert!(index < VD_SHM_SLOT_COUNT as usize);
        // SAFETY: `index` is bounds-checked and the mapping is live for
        // `&self`; the state field is an atomic view.
        unsafe {
            let slot = Self::slot_ptr(self.base, index);
            atomic_u32(std::ptr::addr_of_mut!((*slot).state)).store(state, Ordering::Release);
        }
    }

    /// Force sequence counters for a wrap-around eviction test.
    #[cfg(test)]
    fn set_sequences_for_test(&self, write_seq: u32, read_seq: u32) {
        // SAFETY: the header is inside the live mapping and both fields are
        // atomic views.
        unsafe {
            let hdr = self.base as *mut RingHeader;
            atomic_u32(std::ptr::addr_of_mut!((*hdr).write_seq))
                .store(write_seq, Ordering::Release);
            atomic_u32(std::ptr::addr_of_mut!((*hdr).read_seq)).store(read_seq, Ordering::Release);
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
        if !self.cleanup_on_drop {
            return;
        }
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
    fallback_epoch(std::process::id(), now)
}

/// Mix fallback inputs and fold to 32 bits so the low 16 bits used by the
/// object-token epoch still change when the PID or clock changes.
fn fallback_epoch(pid: u32, now_ns: u64) -> u32 {
    let mixed = u64::from(pid).wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ now_ns;
    let mut epoch = (mixed ^ (mixed >> 32)) as u32;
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
