//! Live audio push worker (Phase 6b Task 10).
//!
//! Ported from the C daemon's `audio_push_thread`: read captured PCM,
//! discard the vendor wrapper's 360 ms of startup samples, encode to raw
//! AAC, and write the frames to the ring anchored to the MAIN video
//! stream's first timestamp. Audio is fanned into the main queue by the
//! Rust bridge and video normalizes against its own first timestamp, so an
//! independent audio anchor would drift lip-sync; frames arriving before
//! the video anchor drop without consuming a sequence number.
//!
//! Ring policy (C): audio is written as `VD_FRAME_TYPE_P` so the ring sheds
//! it before video keyframes under pressure; a full ring drops silently —
//! no eviction, no counters, no drop notification — and every anchored
//! frame consumes one sequence number regardless of the write result.

#[cfg(test)]
mod tests;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, PoisonError};
use std::thread;
use std::time::Duration;

use anyka_sdk::audio::aac::{AacEncoder, AacError, AacFrame};
use anyka_sdk::audio::{Ai, AudioError, PcmFrame};

use crate::protocol::{FrameNotification, STREAM_AUDIO, VD_NOTIFY_LAST_FRAGMENT};
use crate::push::{AudioClock, MainVideoAnchor};
use crate::ring::{Ring, RingFrame, RingWriteError, VD_FRAME_TYPE_P, VD_SHM_SLOT_DATA_SIZE};
use crate::server::FrameNotifier;

/// The vendor wrapper discards the first 360 ms of captured samples.
const AUDIO_WARMUP_MS: u32 = 360;
/// No-data poll pacing (C `PUSH_POLL_SLEEP_MS`).
const PUSH_POLL_INTERVAL: Duration = Duration::from_millis(5);

/// A PCM frame source. The production adapter is the private `AiRef`; tests
/// substitute scripted sources.
pub trait PcmSource {
    /// Read one frame, waiting up to `timeout` for data.
    fn read_frame(&mut self, timeout: Duration) -> Result<PcmFrame, AudioError>;
}

/// An AAC encoder. The production implementation is the SDK's
/// [`AacEncoder`]; tests substitute fakes.
pub trait PcmEncoder {
    /// Encode one PCM frame into zero or more raw AAC frames.
    fn push_pcm(&mut self, pcm: &[i16]) -> Result<Vec<AacFrame>, AacError>;
}

impl PcmEncoder for AacEncoder {
    fn push_pcm(&mut self, pcm: &[i16]) -> Result<Vec<AacFrame>, AacError> {
        AacEncoder::push_pcm(self, pcm)
    }
}

/// The production PCM source: the SDK's `Ai` capture handle. The adapter
/// exists because [`PcmSource::read_frame`] takes a plain timeout while
/// `Ai::read_frame` takes an `Option`.
struct AiRef(Ai);

impl PcmSource for AiRef {
    fn read_frame(&mut self, timeout: Duration) -> Result<PcmFrame, AudioError> {
        self.0.read_frame(Some(timeout))
    }
}

/// The number of interleaved `i16` samples the 360 ms warm-up discards at
/// `sample_rate` for `channels` (1 or 2).
pub fn warmup_sample_count(sample_rate: u32, channels: u8) -> u32 {
    (sample_rate * AUDIO_WARMUP_MS / 1000) * u32::from(channels)
}

/// Tracks the warm-up discard across partial frames: each [`WarmupDiscard::take`]
/// drops up to the remaining sample count from the front of a frame and
/// returns the rest.
pub struct WarmupDiscard {
    remaining: usize,
}

impl WarmupDiscard {
    /// A discard cursor for `sample_rate` Hz capture with `channels`.
    pub fn new(sample_rate: u32, channels: u8) -> Self {
        Self {
            remaining: warmup_sample_count(sample_rate, channels) as usize,
        }
    }

    /// Drop up to the remaining warm-up samples from the front of `pcm` and
    /// return the samples that pass through.
    pub fn take<'a>(&mut self, pcm: &'a [i16]) -> &'a [i16] {
        let discard = self.remaining.min(pcm.len());
        self.remaining -= discard;
        &pcm[discard..]
    }

    /// Samples still to be discarded.
    pub fn remaining(&self) -> usize {
        self.remaining
    }
}

/// The audio push worker loop, ported from C's `audio_push_thread`.
///
/// Exits on the stop flag or a shut-down ring. Read failures and encode
/// failures are logged and skipped — the worker never exits on them, like
/// C's poll-error path. Frames from one read share that frame's raw
/// timestamp and consume consecutive sequence numbers.
pub fn run_audio_worker(
    stop: &AtomicBool,
    source: &mut dyn PcmSource,
    encoder: &mut dyn PcmEncoder,
    ring: &Mutex<Ring>,
    frames: &FrameNotifier,
    anchor: &MainVideoAnchor,
    mut warmup: WarmupDiscard,
) {
    let mut clock = AudioClock::new();
    let mut seq_no: u32 = 0;
    let mut frames_pushed: u64 = 0;
    while !stop.load(Ordering::Acquire) {
        let frame = match source.read_frame(PUSH_POLL_INTERVAL) {
            Ok(frame) => frame,
            // The read already spent the poll budget; continue without
            // another sleep, like C's paced loop.
            Err(AudioError::Timeout) => continue,
            Err(err) => {
                // C counts get-stream errors and sleeps; a read failure is
                // never fatal for the worker.
                crate::logging::init().warn(&format!("audio: frame read failed: {err}"));
                thread::sleep(PUSH_POLL_INTERVAL);
                continue;
            }
        };
        // Discard the vendor wrapper's startup samples first.
        let pcm = warmup.take(&frame.data);
        if pcm.is_empty() {
            thread::sleep(PUSH_POLL_INTERVAL);
            continue;
        }
        let aac_frames = match encoder.push_pcm(pcm) {
            Ok(aac_frames) => aac_frames,
            Err(err) => {
                crate::logging::init().warn(&format!("audio: encode failed: {err}"));
                thread::sleep(PUSH_POLL_INTERVAL);
                continue;
            }
        };
        let raw_ms = frame.timestamp_ms as u32;
        for aac in &aac_frames {
            // C: frames drop — without consuming a sequence number — until
            // the main video stream anchors the shared timestamp origin.
            let Some(first_ms) = anchor.get() else {
                continue;
            };
            let timestamp_ms = clock.normalize(raw_ms, first_ms);
            if aac.data.len() > VD_SHM_SLOT_DATA_SIZE {
                // C: a too-large frame drops silently but still consumes the
                // sequence number.
                crate::logging::init().warn(&format!(
                    "audio: frame too large for a ring slot: len={}",
                    aac.data.len()
                ));
                seq_no = seq_no.wrapping_add(1);
                continue;
            }
            let written = {
                let mut guard = ring.lock().unwrap_or_else(PoisonError::into_inner);
                guard.write(&RingFrame {
                    data: &aac.data,
                    timestamp_ms,
                    seq_no,
                    frame_type: VD_FRAME_TYPE_P,
                    stream_id: STREAM_AUDIO,
                })
            };
            match written {
                Ok(slot_index) => {
                    // C: notify only on a successful write; audio rides the
                    // main channel with the LAST_FRAGMENT flag.
                    let notification = FrameNotification {
                        slot_index: slot_index as u32,
                        frame_len: aac.data.len() as u32,
                        flags: VD_NOTIFY_LAST_FRAGMENT,
                        stream_id: STREAM_AUDIO,
                        seq_no,
                    };
                    if let Err(err) = frames.notify(STREAM_AUDIO, &notification) {
                        crate::logging::init()
                            .warn(&format!("audio: notification write failed: {err}"));
                    }
                    frames_pushed += 1;
                }
                // C: a full ring drops silently — no eviction, no counters,
                // no notification. The sequence number is still consumed.
                Err(RingWriteError::Full | RingWriteError::TooLarge) => {}
                // The ring is being torn down under us: stop now.
                Err(RingWriteError::Shutdown) => return,
            }
            // C increments the sequence once per anchored frame regardless
            // of the write result.
            seq_no = seq_no.wrapping_add(1);
        }
        // C paces every iteration with a 5 ms sleep after processing.
        thread::sleep(PUSH_POLL_INTERVAL);
    }
    crate::logging::init().info(&format!(
        "event=audio_push_lifecycle state=exit frames_pushed={frames_pushed}"
    ));
}

/// The live capture-and-encode chain owned by the audio push slot: the SDK
/// `Ai` capture handle and the `AacEncoder`. Teardown runs in reverse open
/// order (C's `stop_audio_chain`) when the worker ends, the slot stops,
/// or the chain is dropped — so no path leaves the ADC or the encoder open.
pub struct AudioChain {
    source: Option<AiRef>,
    encoder: Option<AacEncoder>,
    channels: u8,
}

impl AudioChain {
    /// A chain from freshly opened hardware, in open order.
    pub fn new(ai: Ai, encoder: AacEncoder, channels: u8) -> Self {
        Self {
            source: Some(AiRef(ai)),
            encoder: Some(encoder),
            channels,
        }
    }

    /// Run the push worker until `stop` is set. The caller tears the chain
    /// down afterwards; a torn-down chain simply does not run.
    pub fn run(
        &mut self,
        stop: &AtomicBool,
        ring: &Mutex<Ring>,
        frames: &FrameNotifier,
        anchor: &MainVideoAnchor,
        sample_rate: u32,
    ) {
        let (Some(source), Some(encoder)) = (self.source.as_mut(), self.encoder.as_mut()) else {
            return;
        };
        run_audio_worker(
            stop,
            source,
            encoder,
            ring,
            frames,
            anchor,
            WarmupDiscard::new(sample_rate, self.channels),
        );
    }

    /// Tear the chain down in reverse open order: the encoder first, then
    /// the capture handle. Idempotent — every step is `Option`-guarded.
    pub fn teardown(&mut self) {
        self.encoder = None;
        if let Some(mut source) = self.source.take()
            && let Err(err) = source.0.stop()
        {
            crate::logging::init().warn(&format!("audio: AI stop failed during teardown: {err}"));
        }
    }
}

impl Drop for AudioChain {
    fn drop(&mut self) {
        // A spawn failure drops the closure without running it; the chain
        // still owes the hardware a reverse-order teardown.
        self.teardown();
    }
}
