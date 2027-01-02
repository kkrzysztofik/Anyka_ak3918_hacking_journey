//! Push timestamp clocks and stream mapping, ported from the C `push.c`.
//!
//! The video clock anchors on the first frame, extends the 32-bit SDK clock
//! with a 64-bit rollover epoch, forward-clamps pathological leaps above
//! [`TS_MAX_FORWARD_MS`], holds the output monotonic on regressions, and
//! learns plausible frame intervals. The audio clock subtracts the main
//! video anchor and clamps into the publishable range.

#[cfg(test)]
mod tests;

use crate::protocol::{STREAM_AUDIO, STREAM_MAIN, STREAM_SUB};

/// Steps larger than this between published timestamps are clamped.
pub const TS_MAX_FORWARD_MS: i64 = 5000;
/// Smallest interval learned as a plausible frame step.
pub const TS_SANE_MIN_MS: i64 = 16;
/// Largest interval learned as a plausible frame step.
pub const TS_SANE_MAX_MS: i64 = 1000;
/// Forward-clamp step cap (VLC rejects deltas beyond ~9 s).
const FORWARD_CLAMP_STEP_MAX: i64 = 250;
/// Initial plausible interval before one is learned (~15 fps).
const INITIAL_SANE_INTERVAL_MS: i64 = 66;

/// Map a stream id to its push-slot index (main 0, sub 1, audio 2).
pub fn slot_index(stream_id: u32) -> Option<usize> {
    match stream_id {
        STREAM_MAIN => Some(0),
        STREAM_SUB => Some(1),
        STREAM_AUDIO => Some(2),
        _ => None,
    }
}

/// Map a stream id to the ring stream id carried in frame notifications;
/// unknown ids map to the main stream, as in C.
pub fn ring_stream_id(stream_id: u32) -> u32 {
    match stream_id {
        STREAM_SUB => STREAM_SUB,
        STREAM_AUDIO => STREAM_AUDIO,
        _ => STREAM_MAIN,
    }
}

/// Video timestamp normalizer for one push stream (C `push_stream_state`
/// timestamp fields + the normalization block of the video push worker).
#[derive(Debug)]
pub struct VideoClock {
    /// First raw timestamp seen; the anchor. `None` before the first frame.
    first_timestamp_ms: Option<u32>,
    /// Previous raw timestamp, for rollover detection.
    last_raw_timestamp_ms: u32,
    /// One `2^32` added per detected clock rollover.
    raw_timestamp_epoch_ms: u64,
    /// Last published timestamp (signed, for the clamp arithmetic).
    last_out_ts_ms: i64,
    /// Last plausible frame interval; the forward-clamp step.
    last_sane_interval_ms: i64,
    /// Signed offset applied after clamps keep later frames continuous.
    ts_corr_ms: i64,
}

impl VideoClock {
    /// A clock before any frame has been seen.
    pub fn new() -> Self {
        Self {
            first_timestamp_ms: None,
            last_raw_timestamp_ms: 0,
            raw_timestamp_epoch_ms: 0,
            last_out_ts_ms: 0,
            last_sane_interval_ms: INITIAL_SANE_INTERVAL_MS,
            ts_corr_ms: 0,
        }
    }

    /// The anchor timestamp, once the first frame has been normalized.
    pub fn first_timestamp_ms(&self) -> Option<u32> {
        self.first_timestamp_ms
    }

    /// Normalize one raw SDK timestamp (milliseconds) to the published
    /// value, exactly as the C video push worker does.
    pub fn normalize(&mut self, raw_timestamp_ms: u32) -> u32 {
        let Some(first_ms) = self.first_timestamp_ms else {
            // First frame: publish the anchor as 0 and start fresh. C resets
            // correction/last-out in start_push before the first frame.
            self.first_timestamp_ms = Some(raw_timestamp_ms);
            self.last_raw_timestamp_ms = raw_timestamp_ms;
            self.raw_timestamp_epoch_ms = 0;
            self.last_out_ts_ms = 0;
            self.ts_corr_ms = 0;
            return 0;
        };
        // The 32-bit SDK clock wraps ~every 49.7 days: a backward jump of
        // more than half the 32-bit space means one rollover (+2^32).
        if raw_timestamp_ms < self.last_raw_timestamp_ms
            && self.last_raw_timestamp_ms - raw_timestamp_ms > u32::MAX / 2
        {
            self.raw_timestamp_epoch_ms += 1u64 << 32;
        }
        let raw64 = self.raw_timestamp_epoch_ms + u64::from(raw_timestamp_ms);
        self.last_raw_timestamp_ms = raw_timestamp_ms;
        // C subtracts against the fixed anchor in 64 bits; a wrap can make
        // this underflow, and the base saturates just the same.
        let delta = raw64.wrapping_sub(u64::from(first_ms));
        let base_ms = if delta > u64::from(u32::MAX) {
            i64::from(u32::MAX)
        } else {
            delta as i64
        };
        // Apply the running correction before judging the step; it is signed,
        // so the candidate can leave the publishable range on either side.
        let mut cand = (base_ms + self.ts_corr_ms).clamp(0, i64::from(u32::MAX));
        let last_out = self.last_out_ts_ms;
        let forward = cand - last_out;
        if forward > TS_MAX_FORWARD_MS {
            // Pathological leap: replace it with the last plausible interval.
            let step = self
                .last_sane_interval_ms
                .clamp(TS_SANE_MIN_MS, FORWARD_CLAMP_STEP_MAX);
            let clamped = (last_out + step).min(i64::from(u32::MAX));
            self.ts_corr_ms += clamped - cand;
            cand = clamped;
        } else if forward <= 0 {
            // Never publish a regression or duplicate PTS: minimal advance.
            let clamped = (last_out + 1).min(i64::from(u32::MAX));
            self.ts_corr_ms += clamped - cand;
            cand = clamped;
        } else if (TS_SANE_MIN_MS..=TS_SANE_MAX_MS).contains(&forward) {
            self.last_sane_interval_ms = forward;
        }
        self.last_out_ts_ms = cand;
        cand as u32
    }
}

impl Default for VideoClock {
    fn default() -> Self {
        Self::new()
    }
}

/// Audio timestamp normalizer: subtracts the main video anchor so audio and
/// video share one clock (C `audio_normalize_timestamp`).
#[derive(Debug)]
pub struct AudioClock {
    /// Previous raw timestamp, for rollover detection.
    last_raw_timestamp_ms: u32,
    /// One `2^32` added per detected clock rollover.
    raw_timestamp_epoch_ms: u64,
}

impl AudioClock {
    /// A clock before any frame has been seen.
    pub fn new() -> Self {
        Self {
            last_raw_timestamp_ms: 0,
            raw_timestamp_epoch_ms: 0,
        }
    }

    /// Normalize one raw audio timestamp against the main video anchor
    /// `first_video_ms`; values below the anchor saturate to 0 and values
    /// above `u32::MAX` clamp to `u32::MAX`.
    pub fn normalize(&mut self, raw_timestamp_ms: u32, first_video_ms: u32) -> u32 {
        if raw_timestamp_ms < self.last_raw_timestamp_ms
            && self.last_raw_timestamp_ms - raw_timestamp_ms > u32::MAX / 2
        {
            self.raw_timestamp_epoch_ms += 1u64 << 32;
        }
        let raw64 = self.raw_timestamp_epoch_ms + u64::from(raw_timestamp_ms);
        self.last_raw_timestamp_ms = raw_timestamp_ms;
        let first64 = u64::from(first_video_ms);
        let delta = raw64.saturating_sub(first64);
        if delta > u64::from(u32::MAX) {
            u32::MAX
        } else {
            delta as u32
        }
    }
}

impl Default for AudioClock {
    fn default() -> Self {
        Self::new()
    }
}
