//! Host tests for the audio push worker policy: 360 ms warm-up discard,
//! anchor-gated drops, sequence accounting, timestamp normalization, and
//! silent full-ring drops. Sources and encoders are fakes; the ring is a
//! real temp ring. No audio hardware is touched.

use super::*;
use crate::protocol::STREAM_AUDIO;
use crate::push::MainVideoAnchor;
use crate::ring::{Ring, RingFrame, VD_FRAME_TYPE_P};
use crate::server::FrameNotifier;
use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

static COUNTER: AtomicU32 = AtomicU32::new(0);

fn test_ring(tag: &str) -> Arc<Mutex<Ring>> {
    let n = COUNTER.fetch_add(1, Ordering::SeqCst);
    let path = PathBuf::from(format!(
        "/tmp/vd-audio-test-{}-{}-{n}.shm",
        std::process::id(),
        tag
    ));
    Arc::new(Mutex::new(Ring::create(&path).expect("ring create")))
}

/// A scripted PCM source. Once the script runs out it raises `stop` so the
/// worker exits cleanly. Optionally anchors the main video after a given
/// number of reads, to exercise the pre-anchor drop policy.
struct FakeSource {
    script: VecDeque<Result<PcmFrame, AudioError>>,
    stop: Arc<AtomicBool>,
    anchor: Option<Arc<MainVideoAnchor>>,
    anchor_value: u32,
    anchor_after_reads: usize,
    reads: usize,
}

impl FakeSource {
    fn new(script: Vec<Result<PcmFrame, AudioError>>, stop: Arc<AtomicBool>) -> Self {
        Self {
            script: script.into_iter().collect(),
            stop,
            anchor: None,
            anchor_value: 0,
            anchor_after_reads: 0,
            reads: 0,
        }
    }

    fn anchoring(mut self, anchor: Arc<MainVideoAnchor>, value: u32, after_reads: usize) -> Self {
        self.anchor = Some(anchor);
        self.anchor_value = value;
        self.anchor_after_reads = after_reads;
        self
    }
}

impl PcmSource for FakeSource {
    fn read_frame(&mut self, _timeout: Duration) -> Result<PcmFrame, AudioError> {
        let result = self.script.pop_front();
        self.reads += 1;
        if let (Some(anchor), true) = (&self.anchor, self.reads == self.anchor_after_reads) {
            anchor.set(self.anchor_value);
        }
        match result {
            Some(frame) => frame,
            None => {
                self.stop.store(true, Ordering::Release);
                Err(AudioError::Timeout)
            }
        }
    }
}

/// A fake encoder emitting a fixed number of fixed-size frames per push.
struct FakeEncoder {
    frames: usize,
    frame_len: usize,
}

impl PcmEncoder for FakeEncoder {
    fn push_pcm(&mut self, _pcm: &[i16]) -> Result<Vec<AacFrame>, AacError> {
        Ok((0..self.frames)
            .map(|i| AacFrame {
                data: vec![0xA0 + i as u8; self.frame_len],
                pts_samples: 0,
                duration_samples: 0,
            })
            .collect())
    }
}

fn pcm_frame(samples: usize, timestamp_ms: u64) -> PcmFrame {
    PcmFrame {
        data: vec![0; samples],
        timestamp_ms,
    }
}

#[test]
fn test_warmup_sample_count_is_360ms() {
    assert_eq!(warmup_sample_count(16000, 1), 5760);
    assert_eq!(warmup_sample_count(8000, 1), 2880);
    assert_eq!(warmup_sample_count(44100, 1), 15876);
    assert_eq!(warmup_sample_count(48000, 1), 17280);
    assert_eq!(warmup_sample_count(16000, 2), 11520);
}

#[test]
fn test_warmup_discard_spans_partial_frames() {
    let mut discard = WarmupDiscard::new(16000, 1); // 5760 samples
    // A frame shorter than the remainder yields nothing.
    assert!(discard.take(&vec![1i16; 1000]).is_empty());
    assert_eq!(discard.remaining(), 4760);
    assert!(discard.take(&vec![2i16; 4000]).is_empty());
    assert_eq!(discard.remaining(), 760);
    // The next frame crosses the boundary: only the first 760 are dropped.
    let frame: Vec<i16> = (0..1000).map(|i| i as i16).collect();
    let rest = discard.take(&frame).to_vec();
    assert_eq!(rest.len(), 240);
    assert_eq!(rest[0], 760);
    assert_eq!(discard.remaining(), 0);
    // After the warm-up everything passes through.
    assert_eq!(discard.take(&frame).len(), 1000);
}

#[test]
fn test_warmup_discard_counts_stereo_channels() {
    let mut discard = WarmupDiscard::new(16000, 2);
    assert_eq!(discard.remaining(), 11520);
    assert!(discard.take(&vec![0i16; 10000]).is_empty());
    let frame = vec![1i16; 2000];
    let rest = discard.take(&frame);
    assert_eq!(rest.len(), 480);
    assert_eq!(discard.remaining(), 0);
}

#[test]
fn test_pre_anchor_drops_do_not_consume_sequence() {
    let ring = test_ring("pre-anchor");
    let anchor = Arc::new(MainVideoAnchor::new());
    let stop = Arc::new(AtomicBool::new(false));
    // The video anchors on the second read: frame 1 (ts 5000) must drop
    // without consuming a sequence; frame 2 (ts 5128) writes seq 0,
    // timestamp 128. Frames carry 6000 samples so the 5760-sample warm-up
    // leaves a remainder on the first frame.
    let mut source = FakeSource::new(
        vec![Ok(pcm_frame(6000, 5000)), Ok(pcm_frame(6000, 5128))],
        Arc::clone(&stop),
    )
    .anchoring(Arc::clone(&anchor), 5000, 2);
    let mut encoder = FakeEncoder {
        frames: 1,
        frame_len: 64,
    };
    run_audio_worker(
        &stop,
        &mut source,
        &mut encoder,
        &ring,
        &FrameNotifier::new(),
        &anchor,
        WarmupDiscard::new(16000, 1),
    );
    let guard = ring.lock().unwrap_or_else(PoisonError::into_inner);
    assert_eq!(guard.header().write_seq, 1);
    let slot = guard.slot(0).expect("slot written");
    assert_eq!(slot.seq_no, 0);
    assert_eq!(slot.timestamp_ms, 128);
    assert_eq!(slot.frame_type, VD_FRAME_TYPE_P);
    assert_eq!(slot.stream_id, STREAM_AUDIO);
}

#[test]
fn test_worker_writes_normalized_frames_with_shared_timestamps() {
    let ring = test_ring("normalize");
    let anchor = Arc::new(MainVideoAnchor::new());
    anchor.set(5000);
    let stop = Arc::new(AtomicBool::new(false));
    // Two reads, two AAC frames each: frames from one read share the
    // frame's timestamp and consume consecutive sequences.
    let mut source = FakeSource::new(
        vec![Ok(pcm_frame(6000, 5000)), Ok(pcm_frame(6000, 5200))],
        Arc::clone(&stop),
    );
    let mut encoder = FakeEncoder {
        frames: 2,
        frame_len: 64,
    };
    run_audio_worker(
        &stop,
        &mut source,
        &mut encoder,
        &ring,
        &FrameNotifier::new(),
        &anchor,
        WarmupDiscard::new(16000, 1),
    );
    let guard = ring.lock().unwrap_or_else(PoisonError::into_inner);
    assert_eq!(guard.header().write_seq, 4);
    let timestamps: Vec<u32> = (0..4)
        .map(|i| guard.slot(i).expect("slot").timestamp_ms)
        .collect();
    assert_eq!(timestamps, vec![0, 0, 200, 200]);
    let seqs: Vec<u32> = (0..4)
        .map(|i| guard.slot(i).expect("slot").seq_no)
        .collect();
    assert_eq!(seqs, vec![0, 1, 2, 3]);
    for i in 0..4 {
        let slot = guard.slot(i).expect("slot");
        assert_eq!(slot.stream_id, STREAM_AUDIO);
        assert_eq!(slot.frame_type, VD_FRAME_TYPE_P);
    }
}

#[test]
fn test_worker_timeout_is_an_idle_poll() {
    let ring = test_ring("idle");
    let anchor = Arc::new(MainVideoAnchor::new());
    anchor.set(1000);
    let stop = Arc::new(AtomicBool::new(false));
    let mut source = FakeSource::new(
        vec![
            Err(AudioError::Timeout),
            Err(AudioError::Timeout),
            Ok(pcm_frame(6000, 1000)),
        ],
        Arc::clone(&stop),
    );
    let mut encoder = FakeEncoder {
        frames: 1,
        frame_len: 32,
    };
    run_audio_worker(
        &stop,
        &mut source,
        &mut encoder,
        &ring,
        &FrameNotifier::new(),
        &anchor,
        WarmupDiscard::new(16000, 1),
    );
    assert_eq!(
        ring.lock()
            .unwrap_or_else(PoisonError::into_inner)
            .header()
            .write_seq,
        1
    );
}

#[test]
fn test_worker_read_error_keeps_worker_alive() {
    let ring = test_ring("read-err");
    let anchor = Arc::new(MainVideoAnchor::new());
    anchor.set(0);
    let stop = Arc::new(AtomicBool::new(false));
    let mut source = FakeSource::new(
        vec![
            Err(AudioError::Io(std::io::Error::other("fake read failure"))),
            Ok(pcm_frame(6000, 50)),
        ],
        Arc::clone(&stop),
    );
    let mut encoder = FakeEncoder {
        frames: 1,
        frame_len: 16,
    };
    run_audio_worker(
        &stop,
        &mut source,
        &mut encoder,
        &ring,
        &FrameNotifier::new(),
        &anchor,
        WarmupDiscard::new(16000, 1),
    );
    let guard = ring.lock().unwrap_or_else(PoisonError::into_inner);
    assert_eq!(guard.header().write_seq, 1);
    assert_eq!(guard.slot(0).expect("slot").timestamp_ms, 50);
}

#[test]
fn test_worker_full_ring_drops_silently_without_eviction() {
    let ring = test_ring("full");
    let anchor = Arc::new(MainVideoAnchor::new());
    anchor.set(0);
    // Fill all eight slots with P frames first.
    {
        let mut guard = ring.lock().unwrap_or_else(PoisonError::into_inner);
        for i in 0..8 {
            guard
                .write(&RingFrame {
                    data: &[0u8; 8],
                    timestamp_ms: i,
                    seq_no: i,
                    frame_type: VD_FRAME_TYPE_P,
                    stream_id: STREAM_AUDIO,
                })
                .expect("fill write");
        }
        assert_eq!(guard.header().write_seq, 8);
    }
    let stop = Arc::new(AtomicBool::new(false));
    let mut source = FakeSource::new(vec![Ok(pcm_frame(6000, 10))], Arc::clone(&stop));
    let mut encoder = FakeEncoder {
        frames: 1,
        frame_len: 16,
    };
    run_audio_worker(
        &stop,
        &mut source,
        &mut encoder,
        &ring,
        &FrameNotifier::new(),
        &anchor,
        WarmupDiscard::new(16000, 1),
    );
    let guard = ring.lock().unwrap_or_else(PoisonError::into_inner);
    // The audio frame dropped silently: no write, no eviction, and the
    // pre-existing P frames are untouched.
    assert_eq!(guard.header().write_seq, 8);
    assert_eq!(guard.slot(0).expect("slot 0 intact").seq_no, 0);
}
