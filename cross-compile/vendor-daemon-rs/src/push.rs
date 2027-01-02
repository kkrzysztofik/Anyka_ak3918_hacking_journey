//! Push timestamp clocks, stream mapping, and the video push workers,
//! ported from the C `push.c`.
//!
//! The video clock anchors on the first frame, extends the 32-bit SDK clock
//! with a 64-bit rollover epoch, forward-clamps pathological leaps above
//! [`TS_MAX_FORWARD_MS`], holds the output monotonic on regressions, and
//! learns plausible frame intervals. The audio clock subtracts the main
//! video anchor and clamps into the publishable range.
//!
//! [`PushManager`] owns the three push slots and their workers: each worker
//! polls its [`VideoPushSource`], normalizes timestamps, applies the ring
//! overflow policy (I-frame priority eviction, P-frame drop counters), and
//! pushes 20-byte frame notifications. The main slot additionally drives
//! the `/tmp/vd_heartbeat` liveness file every 300 frames.

#[cfg(test)]
mod tests;

use std::fs::OpenOptions;
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::Duration;

use anyka_sdk::venc::{VencError, VencStream};

use crate::protocol::{
    FrameNotification, STREAM_AUDIO, STREAM_MAIN, STREAM_SUB, VD_NOTIFY_FRAME_DROPPED,
    VD_NOTIFY_LAST_FRAGMENT,
};
use crate::ring::{
    Ring, RingFrame, RingWriteError, VD_FRAME_TYPE_I, VD_FRAME_TYPE_P, VD_SHM_SLOT_DATA_SIZE,
};
use crate::server::FrameNotifier;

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

// ---- Task 7: video push workers -------------------------------------------

/// No-data poll sleep (C `PUSH_POLL_SLEEP_MS`).
const PUSH_POLL_INTERVAL: Duration = Duration::from_millis(5);
/// No-data polls between liveness warnings (C `PUSH_NO_DATA_WARN_INTERVAL`).
const PUSH_NO_DATA_WARN_INTERVAL: u64 = 200;
/// Fatal no-data polls, ~30 s at the 5 ms sleep (C `PUSH_NO_DATA_EXIT_THRESHOLD`).
const PUSH_NO_DATA_EXIT_THRESHOLD: u64 = 6000;
/// Worker join bound (C `PUSH_JOIN_TIMEOUT_SEC`).
const PUSH_JOIN_TIMEOUT: Duration = Duration::from_secs(3);
/// Main-stream liveness file (C `PUSH_HEARTBEAT_PATH`).
const HEARTBEAT_PATH: &str = "/tmp/vd_heartbeat";
/// Heartbeat cadence in pushed frames (C `frames_pushed % 300 == 0`).
const HEARTBEAT_FRAME_INTERVAL: u64 = 300;

/// One encoded frame delivered by a [`VideoPushSource`].
pub struct VideoFrame {
    /// Encoded payload bytes.
    pub data: Vec<u8>,
    /// Raw SDK timestamp in milliseconds.
    pub timestamp_ms: u64,
    /// Encoder sequence number.
    pub sequence: u64,
    /// Whether this frame is an intra frame.
    pub intra: bool,
}

/// Why a source poll ended without a frame.
pub enum SourceError {
    /// The poll window elapsed without a frame.
    Timeout,
    /// The source is finished; the worker exits cleanly.
    Closed,
    /// The source failed; the worker exits the process (C: fatal SDK error).
    Fatal(String),
}

/// Frame source for a video push worker. The production adapter is
/// [`VencStreamSource`]; tests substitute scripted sources.
pub trait VideoPushSource: Send {
    /// Wait up to `timeout` for the next frame.
    fn poll_frame(&mut self, timeout: Duration) -> Result<VideoFrame, SourceError>;
}

/// Production [`VideoPushSource`]: adapts a live encoder stream handle
/// registered by `CMD_VENC_REQUEST_STREAM`.
pub struct VencStreamSource {
    stream: Arc<VencStream>,
}

impl VencStreamSource {
    /// Wrap a live encoder stream.
    pub fn new(stream: Arc<VencStream>) -> Self {
        Self { stream }
    }
}

impl VideoPushSource for VencStreamSource {
    fn poll_frame(&mut self, timeout: Duration) -> Result<VideoFrame, SourceError> {
        match self.stream.recv_timeout(timeout) {
            // `into_data` consumes the frame, so read the metadata first.
            Ok(frame) => Ok(VideoFrame {
                timestamp_ms: frame.timestamp_ms(),
                sequence: frame.sequence(),
                intra: frame.is_intra(),
                data: frame.into_data(),
            }),
            Err(VencError::Timeout(_)) => Err(SourceError::Timeout),
            Err(VencError::StreamClosed) => Err(SourceError::Closed),
            Err(err) => Err(SourceError::Fatal(err.to_string())),
        }
    }
}

/// What the worker should do after `count` consecutive no-data polls.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NoDataAction {
    /// Keep polling.
    Continue,
    /// Log a liveness warning.
    Warn,
    /// Exit the process (C: fatal; the supervisor restarts the daemon).
    Exit,
}

/// Classify a no-data streak exactly as C does: warn every 200 polls,
/// fatal at 6000 (~30 s at the 5 ms poll sleep).
pub fn no_data_action(count: u64) -> NoDataAction {
    if count >= PUSH_NO_DATA_EXIT_THRESHOLD {
        NoDataAction::Exit
    } else if count > 0 && count.is_multiple_of(PUSH_NO_DATA_WARN_INTERVAL) {
        NoDataAction::Warn
    } else {
        NoDataAction::Continue
    }
}

/// Whether a heartbeat write is due: main slot only, every
/// [`HEARTBEAT_FRAME_INTERVAL`] frames pushed (C: `stream_id == 0` and
/// `frames_pushed % 300 == 0`).
fn heartbeat_due(slot: usize, frames_pushed: u64) -> bool {
    slot == 0 && frames_pushed > 0 && frames_pushed.is_multiple_of(HEARTBEAT_FRAME_INTERVAL)
}

/// Write the main-stream liveness file: the frames-pushed count, C style.
///
/// `O_NOFOLLOW | O_NONBLOCK` rejects a planted symlink and fails fast on a
/// FIFO instead of blocking the worker; the regular-file check then rejects
/// anything else. Every failure is skipped silently: liveness must never
/// take the video pipeline down.
fn write_heartbeat(path: &Path, frames_pushed: u64) {
    let file = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o644)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path);
    let Ok(mut file) = file else {
        return;
    };
    let Ok(metadata) = file.metadata() else {
        return;
    };
    if !metadata.is_file() {
        crate::logging::init().warn("heartbeat path is not a regular file, skipping");
        return;
    }
    let _ = writeln!(file, "{frames_pushed}");
}

/// The main video stream's first raw timestamp. C publishes it under the
/// ring lock before the first write so the audio worker (Task 10) can pair
/// the anchor with a zero-based clock; it clears on every main-slot start.
pub struct MainVideoAnchor {
    raw_first_ms: Mutex<Option<u32>>,
}

impl MainVideoAnchor {
    /// An anchor before the first main frame.
    pub fn new() -> Self {
        Self {
            raw_first_ms: Mutex::new(None),
        }
    }

    /// Publish the first raw timestamp. Only the main-slot worker writes
    /// this, so a plain overwrite is correct.
    pub fn set(&self, raw_first_ms: u32) {
        *self.lock() = Some(raw_first_ms);
    }

    /// The published anchor, if any.
    pub fn get(&self) -> Option<u32> {
        *self.lock()
    }

    /// Clear the anchor for a fresh push session.
    pub fn clear(&self) {
        *self.lock() = None;
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Option<u32>> {
        self.raw_first_ms
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }
}

impl Default for MainVideoAnchor {
    fn default() -> Self {
        Self::new()
    }
}

/// Lifecycle state of one push slot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SlotStatus {
    /// No worker.
    Free,
    /// A worker is running.
    Active,
    /// A previous worker outlived its join timeout and was detached; the
    /// slot must not be reused (C: `join_pending`).
    JoinPending,
}

/// Why a push slot start was refused.
#[derive(Debug, thiserror::Error)]
pub enum StartError {
    /// The stream id maps to no slot.
    #[error("stream id maps to no push slot")]
    InvalidSlot,
    /// The slot holds a detached worker that may still touch shared state.
    #[error("push slot holds a detached worker")]
    JoinPending,
    /// The worker thread could not be spawned.
    #[error("worker thread spawn failed: {0}")]
    Spawn(std::io::Error),
}

struct PushSlot {
    active: bool,
    join_pending: bool,
    handle: Option<JoinHandle<()>>,
    stop_flag: Arc<AtomicBool>,
    completion: Option<mpsc::Receiver<()>>,
}

/// The three push slots (main, sub, audio), their workers, and the join
/// policy. Ported from C's `g_push_streams` plus
/// `handle_venc_start_push`/`stop_push_slot` and the audio start/stop
/// handlers.
pub struct PushManager {
    slots: Vec<PushSlot>,
    join_timeout: Duration,
    anchor: Arc<MainVideoAnchor>,
    ring: Arc<Mutex<Ring>>,
    frames: FrameNotifier,
}

impl PushManager {
    /// A manager with the production join timeout (C: 3 s).
    pub fn new(ring: Arc<Mutex<Ring>>, frames: FrameNotifier) -> Self {
        Self::with_join_timeout(ring, frames, PUSH_JOIN_TIMEOUT)
    }

    /// A manager with an explicit join timeout (tests use a short one).
    pub fn with_join_timeout(
        ring: Arc<Mutex<Ring>>,
        frames: FrameNotifier,
        join_timeout: Duration,
    ) -> Self {
        let slots = [STREAM_MAIN, STREAM_SUB, STREAM_AUDIO]
            .into_iter()
            .map(|_| PushSlot {
                active: false,
                join_pending: false,
                handle: None,
                stop_flag: Arc::new(AtomicBool::new(false)),
                completion: None,
            })
            .collect();
        Self {
            slots,
            join_timeout,
            anchor: Arc::new(MainVideoAnchor::new()),
            ring,
            frames,
        }
    }

    /// The shared main-video anchor (Task 10's audio worker reads it).
    pub fn anchor(&self) -> Arc<MainVideoAnchor> {
        Arc::clone(&self.anchor)
    }

    /// The lifecycle state of the slot a stream id maps to; unknown ids
    /// report [`SlotStatus::Free`] (callers reject them via
    /// [`slot_index`] before starting).
    pub fn slot_status(&mut self, stream_id: u32) -> SlotStatus {
        let Some(index) = slot_index(stream_id) else {
            return SlotStatus::Free;
        };
        self.reap_finished(index);
        let slot = &self.slots[index];
        if slot.join_pending {
            SlotStatus::JoinPending
        } else if slot.active {
            SlotStatus::Active
        } else {
            SlotStatus::Free
        }
    }

    /// Reap a worker that exited on its own (for example on `StreamClosed`).
    /// Without this, the slot would keep reporting `Active` while nothing
    /// polled the encoder, and a later `start` would be silently swallowed.
    fn reap_finished(&mut self, index: usize) {
        let slot = &mut self.slots[index];
        if !slot.active || slot.join_pending {
            return;
        }
        let finished = match slot.completion.as_ref() {
            Some(completion) => match completion.try_recv() {
                Ok(()) | Err(mpsc::TryRecvError::Disconnected) => true,
                Err(mpsc::TryRecvError::Empty) => false,
            },
            None => true,
        };
        if !finished {
            return;
        }
        if let Some(handle) = slot.handle.take() {
            let _ = handle.join();
        }
        slot.completion = None;
        slot.active = false;
    }

    /// Whether any slot holds a detached worker; shutdown must fail loudly
    /// then, because the worker may still write through the ring mapping.
    pub fn any_join_pending(&self) -> bool {
        self.slots.iter().any(|slot| slot.join_pending)
    }

    /// Start the video worker for `stream_id` on `source`.
    ///
    /// C order: the slot policy first (join-pending refuses, an active slot
    /// is an idempotent success), then the caller's token resolution. The
    /// ring resets only when no other slot is active, and the main anchor
    /// clears so a new session re-anchors.
    pub fn start_video(
        &mut self,
        stream_id: u32,
        mut source: Box<dyn VideoPushSource>,
    ) -> Result<(), StartError> {
        let ring = Arc::clone(&self.ring);
        let frames = self.frames.clone();
        let anchor = Arc::clone(&self.anchor);
        self.start_slot(stream_id, format!("vd-push-{stream_id}"), move |stop| {
            run_video_worker(
                stream_id,
                &stop,
                source.as_mut(),
                &ring,
                &frames,
                &anchor,
                Path::new(HEARTBEAT_PATH),
            );
        })
    }

    /// Start the audio push worker (Task 10) with `body` as its loop.
    ///
    /// The caller's body owns the audio chain and tears it down when the
    /// loop ends, so every stop path — slot stop, stop-all, shutdown —
    /// closes the ADC and the encoder after the worker joins.
    pub fn start_audio_slot(
        &mut self,
        body: impl FnOnce(Arc<AtomicBool>) + Send + 'static,
    ) -> Result<(), StartError> {
        self.start_slot(STREAM_AUDIO, "vd-push-audio".to_string(), body)
    }

    /// The shared slot-start policy: slot validation, the idempotence and
    /// join-pending rules, the main-slot anchor clear, the ring reset when
    /// no other slot is active, and the bounded spawn with its completion
    /// channel. A spawn failure drops `body` without running it.
    fn start_slot(
        &mut self,
        stream_id: u32,
        thread_name: String,
        body: impl FnOnce(Arc<AtomicBool>) + Send + 'static,
    ) -> Result<(), StartError> {
        let Some(index) = slot_index(stream_id) else {
            return Err(StartError::InvalidSlot);
        };
        self.reap_finished(index);
        if self.slots[index].join_pending {
            return Err(StartError::JoinPending);
        }
        if self.slots[index].active {
            // Idempotent: C logs "already active, ignoring" and answers OK.
            return Ok(());
        }
        // A fresh session re-anchors the main slot (C resets the timestamp
        // state under the ring lock on start).
        if index == 0 {
            self.anchor.clear();
        }
        // The first active push resets the ring; a later start must not
        // reset underneath a stream that is already publishing.
        let any_other_active = self
            .slots
            .iter()
            .enumerate()
            .any(|(i, slot)| i != index && slot.active);
        if !any_other_active {
            self.ring
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .reset();
        }
        let stop_flag = Arc::new(AtomicBool::new(false));
        let (completion_tx, completion) = mpsc::channel();
        // The closure owns one stop-flag view; the slot keeps the other.
        let closure_stop_flag = Arc::clone(&stop_flag);
        let handle = std::thread::Builder::new()
            .name(thread_name)
            .spawn(move || {
                body(Arc::clone(&closure_stop_flag));
                // A send failure only means the receiver was dropped, which
                // happens once stop gave up waiting; nothing to do then.
                let _ = completion_tx.send(());
            })
            .map_err(StartError::Spawn)?;
        self.slots[index] = PushSlot {
            active: true,
            join_pending: false,
            handle: Some(handle),
            stop_flag: Arc::clone(&stop_flag),
            completion: Some(completion),
        };
        Ok(())
    }

    /// Stop the slot a stream id maps to and join its worker.
    ///
    /// `Ok` means the worker is gone (or was never started, or the id maps
    /// to no slot - C's out-of-range no-op). `Err` means the join timed
    /// out: the worker was detached and the slot is join-pending for the
    /// life of the process, exactly as C's `stop_push_slot` reports. The
    /// error carries the reason (join-pending slot or join timeout).
    pub fn stop_slot(&mut self, stream_id: u32) -> Result<(), std::io::Error> {
        let Some(index) = slot_index(stream_id) else {
            // C: an out-of-range index is a no-op success.
            return Ok(());
        };
        let slot = &mut self.slots[index];
        if slot.join_pending {
            // Never retried: the worker was detached and cannot become
            // joinable (C: join_pending persists for the process's life).
            return Err(std::io::Error::other("push slot is join-pending"));
        }
        if !slot.active {
            return Ok(());
        }
        slot.stop_flag.store(true, Ordering::Release);
        let joined = slot
            .completion
            .as_ref()
            .and_then(|completion| completion.recv_timeout(self.join_timeout).ok())
            .is_some();
        if !joined {
            // Timeout: detach by dropping the handle. The worker may still
            // touch the ring mapping, so teardown must not free it.
            slot.handle = None;
            slot.active = false;
            slot.completion = None;
            slot.join_pending = true;
            return Err(std::io::Error::other("push worker join timed out"));
        }
        if let Some(handle) = slot.handle.take() {
            // The worker already signalled completion; the join only reaps
            // it. A panicking worker never sends, so this cannot hang here.
            let _ = handle.join();
        }
        slot.completion = None;
        slot.active = false;
        Ok(())
    }

    /// Stop every slot (C's stop-all: any failure fails the whole stop).
    pub fn stop_all(&mut self) -> Result<(), std::io::Error> {
        let mut failed = false;
        for stream_id in [STREAM_MAIN, STREAM_SUB, STREAM_AUDIO] {
            if self.stop_slot(stream_id).is_err() {
                failed = true;
            }
        }
        if failed {
            Err(std::io::Error::other(
                "at least one push worker failed to stop",
            ))
        } else {
            Ok(())
        }
    }
}
/// The video push worker loop, ported from C's `push_frame_thread`.
///
/// Polls the source, normalizes timestamps against a per-worker clock (the
/// main slot additionally anchors [`MainVideoAnchor`]), applies the ring
/// overflow policy (I-frame priority eviction, P-frame drop counters), and
/// pushes 20-byte notifications. Exits cleanly on [`SourceError::Closed`]
/// or the stop flag; a [`SourceError::Fatal`] or the no-data exit threshold
/// calls [`crate::sys::exit_now`], matching C's crash-only policy.
fn run_video_worker(
    stream_id: u32,
    stop_flag: &AtomicBool,
    source: &mut dyn VideoPushSource,
    ring: &Mutex<Ring>,
    frames: &FrameNotifier,
    anchor: &MainVideoAnchor,
    heartbeat_path: &Path,
) {
    // The manager only spawns ids that map to a slot; the guard keeps the
    // derivation total without an unwrap.
    let Some(slot) = slot_index(stream_id) else {
        return;
    };
    let logger = crate::logging::init();
    let ring_stream_id = ring_stream_id(stream_id);
    let mut clock = VideoClock::new();
    let mut frames_pushed: u64 = 0;
    let mut no_data_count: u64 = 0;
    while !stop_flag.load(Ordering::Acquire) {
        let frame = match source.poll_frame(PUSH_POLL_INTERVAL) {
            Ok(frame) => frame,
            Err(SourceError::Timeout) => {
                no_data_count += 1;
                match no_data_action(no_data_count) {
                    NoDataAction::Continue => continue,
                    NoDataAction::Warn => {
                        logger.warn(&format!(
                            "stream={stream_id} no data for {no_data_count} polls"
                        ));
                        continue;
                    }
                    NoDataAction::Exit => {
                        logger.error(&format!(
                            "stream={stream_id} no data for {no_data_count} polls, exiting"
                        ));
                        crate::sys::exit_now(1);
                    }
                }
            }
            Err(SourceError::Closed) => break,
            Err(SourceError::Fatal(err)) => {
                logger.error(&format!("stream={stream_id} source failed: {err}"));
                crate::sys::exit_now(1);
            }
        };
        no_data_count = 0;
        let raw_timestamp_ms = frame.timestamp_ms as u32;
        let seq_no = frame.sequence as u32;
        let frame_type = if frame.intra {
            VD_FRAME_TYPE_I
        } else {
            VD_FRAME_TYPE_P
        };
        // C publishes the main anchor under the ring lock before the first
        // write; the audio worker must never pair a flag with a stale anchor.
        if slot == 0 && anchor.get().is_none() {
            anchor.set(raw_timestamp_ms);
        }
        let timestamp_ms = clock.normalize(raw_timestamp_ms);
        if frame.data.len() > VD_SHM_SLOT_DATA_SIZE {
            // Deliberate 6b deviation: C lets the oversized frame reach the
            // ring write and drop-notify; we skip it silently (no counters,
            // no notification) per the task and design doc.
            logger.warn(&format!(
                "stream={stream_id} frame_too_large len={} max={}",
                frame.data.len(),
                VD_SHM_SLOT_DATA_SIZE
            ));
            continue;
        }
        let mut drop_notify = false;
        let written_slot = {
            let mut guard = ring.lock().unwrap_or_else(PoisonError::into_inner);
            let result = guard.write(&RingFrame {
                data: &frame.data,
                timestamp_ms,
                seq_no,
                frame_type,
                stream_id: ring_stream_id,
            });
            match result {
                Ok(slot_index) => Some(slot_index),
                Err(RingWriteError::Full) => {
                    guard.note_overflow();
                    if frame.intra {
                        // I-frame priority: evict the oldest P frame and
                        // retry once (C's vd_ring_evict_oldest_pframe path).
                        // A second failure drops silently, as in C.
                        if guard.evict_oldest_pframe().is_some() {
                            guard.note_eviction();
                            guard
                                .write(&RingFrame {
                                    data: &frame.data,
                                    timestamp_ms,
                                    seq_no,
                                    frame_type,
                                    stream_id: ring_stream_id,
                                })
                                .ok()
                        } else {
                            None
                        }
                    } else {
                        guard.note_dropped();
                        drop_notify = true;
                        None
                    }
                }
                // TooLarge is pre-checked above; Shutdown ends the session.
                Err(RingWriteError::TooLarge) | Err(RingWriteError::Shutdown) => None,
            }
        };
        if let Some(slot_index) = written_slot {
            let notification = FrameNotification {
                slot_index: slot_index as u32,
                frame_len: frame.data.len() as u32,
                flags: VD_NOTIFY_LAST_FRAGMENT,
                stream_id: ring_stream_id,
                seq_no,
            };
            if let Err(err) = frames.notify(stream_id, &notification) {
                logger.warn(&format!(
                    "stream={stream_id} notification write failed: {err}"
                ));
            }
            frames_pushed += 1;
            if heartbeat_due(slot, frames_pushed) {
                write_heartbeat(heartbeat_path, frames_pushed);
            }
        } else if drop_notify {
            // C: P/Pi frames dropped during overflow get a drop notification
            // (slot 0, zero length); the result is best-effort.
            let notification = FrameNotification {
                slot_index: 0,
                frame_len: 0,
                flags: VD_NOTIFY_FRAME_DROPPED,
                stream_id: ring_stream_id,
                seq_no,
            };
            let _ = frames.notify(stream_id, &notification);
        }
    }
}
