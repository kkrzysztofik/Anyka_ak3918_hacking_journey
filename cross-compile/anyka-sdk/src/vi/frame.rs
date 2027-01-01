// SPDX-License-Identifier: GPL-3.0-or-later
//! Owned VI frame views. The last clone of a frame returns its slot to V4L2.

use std::sync::Arc;

use super::{DmaBuffer, ViShared};

/// One leased main/sub frame pair from a dequeued V4L2 buffer.
///
/// The main and sub views are planar I420 bytes. Clones share the lease; the
/// last clone dropped returns the V4L2 slot to the driver. Returned frames
/// carry a nonzero timestamp and a sequence number assigned by
/// [`Vi::get_frame`](crate::vi::Vi::get_frame).
pub struct ViFrame {
    lease: Arc<FrameLease>,
}

pub(super) struct FrameLease {
    shared: Arc<ViShared>,
    slot: usize,
    buffer: Arc<dyn DmaBuffer>,
    main_len: usize,
    sub_len: usize,
    timestamp_ms: u64,
    sequence: u64,
}

impl ViFrame {
    pub(super) fn new(
        shared: Arc<ViShared>,
        slot: usize,
        buffer: Arc<dyn DmaBuffer>,
        main_len: usize,
        sub_len: usize,
        timestamp_ms: u64,
        sequence: u64,
    ) -> Self {
        Self {
            lease: Arc::new(FrameLease {
                shared,
                slot,
                buffer,
                main_len,
                sub_len,
                timestamp_ms,
                sequence,
            }),
        }
    }

    /// Presentation timestamp in milliseconds derived from the V4L2 buffer.
    ///
    /// Frames with a zero timestamp are discarded by `get_frame`, so returned
    /// frames always have a nonzero timestamp.
    pub fn timestamp_ms(&self) -> u64 {
        self.lease.timestamp_ms
    }

    /// Per-session sequence number assigned by `get_frame`.
    ///
    /// It increments for every buffer `get_frame` dequeues, including frames
    /// discarded as warmup or zero-timestamp frames, and continues across
    /// capture restarts. It is not the V4L2 buffer sequence, and consecutive
    /// returned frames are not guaranteed to have consecutive numbers.
    pub fn seq(&self) -> u64 {
        self.lease.sequence
    }

    /// Borrowed main-channel data in planar I420 layout.
    pub fn main(&self) -> &[u8] {
        self.lease
            .buffer
            .bytes()
            .get(..self.lease.main_len)
            .unwrap_or(&[])
    }

    /// Borrowed sub-channel data in planar I420 layout.
    pub fn sub(&self) -> &[u8] {
        self.lease
            .buffer
            .bytes()
            .get(self.lease.main_len..)
            .and_then(|rest| rest.get(..self.lease.sub_len))
            .unwrap_or(&[])
    }

    /// Physical address of `offset` bytes into the leased V4L2 slot.
    #[allow(dead_code)] // connected by the VENC service in Task 2.
    pub(crate) fn phys_at(&self, offset: usize) -> Option<u32> {
        let offset = u32::try_from(offset).ok()?;
        self.lease.buffer.phys().checked_add(offset)
    }

    /// Length in bytes of the main-channel slice.
    pub fn main_len(&self) -> usize {
        self.lease.main_len
    }

    /// Length in bytes of the sub-channel slice.
    pub fn sub_len(&self) -> usize {
        self.lease.sub_len
    }
}

impl Clone for ViFrame {
    fn clone(&self) -> Self {
        Self {
            lease: Arc::clone(&self.lease),
        }
    }
}

impl Drop for FrameLease {
    fn drop(&mut self) {
        self.shared.release_slot(self.slot);
    }
}
