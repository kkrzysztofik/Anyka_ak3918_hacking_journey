// SPDX-License-Identifier: GPL-3.0-or-later
//! Owned VI frame views. The last clone of a frame returns its slot to V4L2.

use std::sync::Arc;

use super::{DmaBuffer, ViShared};

/// One leased main/sub frame pair from a dequeued V4L2 buffer.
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

    pub fn timestamp_ms(&self) -> u64 {
        self.lease.timestamp_ms
    }

    pub fn seq(&self) -> u64 {
        self.lease.sequence
    }

    pub fn main(&self) -> &[u8] {
        self.lease
            .buffer
            .bytes()
            .get(..self.lease.main_len)
            .unwrap_or(&[])
    }

    pub fn sub(&self) -> &[u8] {
        self.lease
            .buffer
            .bytes()
            .get(self.lease.main_len..)
            .and_then(|rest| rest.get(..self.lease.sub_len))
            .unwrap_or(&[])
    }

    pub fn main_len(&self) -> usize {
        self.lease.main_len
    }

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
