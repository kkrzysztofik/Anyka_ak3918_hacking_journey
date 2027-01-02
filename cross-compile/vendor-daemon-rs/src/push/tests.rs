//! Stream mapping plus the video/audio timestamp rules, including every
//! case from the C `tests/test_push_slots.c`.

use super::*;
use crate::protocol::{STREAM_AUDIO, STREAM_MAIN, STREAM_SUB};

#[test]
fn test_slot_index_matches_c_push_slot_index() {
    assert_eq!(slot_index(STREAM_MAIN), Some(0));
    assert_eq!(slot_index(STREAM_SUB), Some(1));
    assert_eq!(slot_index(STREAM_AUDIO), Some(2));
    // Unknown ids are rejected.
    assert_eq!(slot_index(99), None);
    assert_eq!(slot_index(u32::MAX), None);
}

#[test]
fn test_ring_stream_id_matches_c_mapping() {
    assert_eq!(ring_stream_id(STREAM_MAIN), STREAM_MAIN);
    assert_eq!(ring_stream_id(STREAM_SUB), STREAM_SUB);
    assert_eq!(ring_stream_id(STREAM_AUDIO), STREAM_AUDIO);
    // Unknown ids map to the main ring id, as in C's default arm.
    assert_eq!(ring_stream_id(99), STREAM_MAIN);
}

#[test]
fn test_audio_plain_subtraction_before_any_rollover() {
    // C test_push_slots: audio_normalize_timestamp(&st, 5000, 1000) == 4000.
    let mut clock = AudioClock::new();
    assert_eq!(clock.normalize(5000, 1000), 4000);
}

#[test]
fn test_audio_below_anchor_saturates_to_zero() {
    // C test_push_slots: below the anchor (e.g. after a wrap) saturates to 0,
    // not unsigned wrap.
    let mut clock = AudioClock::new();
    assert_eq!(clock.normalize(900, 1000), 0);
}

#[test]
fn test_audio_rollover_adds_2_pow_32_epoch() {
    // C test_push_slots: a backward jump > half the 32-bit space is one clock
    // rollover; the epoch adds 2^32 so the normalized value stays monotonic.
    let mut clock = AudioClock::new();
    // Arm the detector the way the C test does (last_raw = UINT32_MAX - 100).
    clock.normalize(u32::MAX - 100, 1000);
    let expected = ((1u64 << 32) + 200 - 1000) as u32;
    assert_eq!(clock.normalize(200, 1000), expected);
}

#[test]
fn test_audio_above_u32_max_clamps() {
    // With the epoch extended, the delta can exceed u32::MAX; C clamps.
    let mut clock = AudioClock::new();
    clock.normalize(u32::MAX - 100, 0);
    assert_eq!(clock.normalize(100, 0), u32::MAX);
}

#[test]
fn test_video_first_frame_anchors_and_returns_zero() {
    let mut clock = VideoClock::new();
    assert_eq!(clock.first_timestamp_ms(), None);
    assert_eq!(clock.normalize(12_345), 0);
    assert_eq!(clock.first_timestamp_ms(), Some(12_345));
}

#[test]
fn test_video_duplicate_or_backward_raw_advances_by_one() {
    let mut clock = VideoClock::new();
    assert_eq!(clock.normalize(500), 0);
    // Equal timestamp: never publish a duplicate PTS; minimal advance.
    assert_eq!(clock.normalize(500), 1);
    // A backward raw jump makes the anchor delta wrap in 64 bits, so the
    // base saturates at u32::MAX and the forward clamp advances by the last
    // sane interval (66 initially): 1 + 66.
    assert_eq!(clock.normalize(499), 67);
}

#[test]
fn test_video_normal_interval_is_learned_and_applied() {
    let mut clock = VideoClock::new();
    assert_eq!(clock.normalize(1000), 0);
    // 33 ms step is inside [16, 1000]: learned and published as-is.
    assert_eq!(clock.normalize(1033), 33);
    assert_eq!(clock.normalize(1066), 66);
    assert_eq!(clock.normalize(1099), 99);
}

#[test]
fn test_video_forward_clamp_uses_initial_interval_66() {
    let mut clock = VideoClock::new();
    assert_eq!(clock.normalize(0), 0);
    // A 10 s leap is pathological: clamp to last_out + 66 (initial sane).
    assert_eq!(clock.normalize(10_000), 66);
    // The running correction keeps the next normal frame continuous.
    assert_eq!(clock.normalize(10_033), 99);
}

#[test]
fn test_video_forward_clamp_uses_learned_interval() {
    let mut clock = VideoClock::new();
    assert_eq!(clock.normalize(0), 0);
    assert_eq!(clock.normalize(33), 33);
    // Learned 33 ms interval, not the initial 66.
    assert_eq!(clock.normalize(10_000), 66);
}

#[test]
fn test_video_forward_clamp_step_capped_at_250() {
    let mut clock = VideoClock::new();
    assert_eq!(clock.normalize(0), 0);
    // A 500 ms interval is learnable (<= 1000).
    assert_eq!(clock.normalize(500), 500);
    // The forward-clamp step is capped at 250 even with a learned 500.
    assert_eq!(clock.normalize(20_000), 750);
}

#[test]
fn test_video_negative_candidate_saturates_and_stays_monotonic() {
    let mut clock = VideoClock::new();
    assert_eq!(clock.normalize(0), 0);
    assert_eq!(clock.normalize(10_000), 66);
    // Correction drives the candidate below zero; it saturates to 0 and the
    // output still advances monotonically.
    assert_eq!(clock.normalize(100), 67);
    assert_eq!(clock.normalize(0), 68);
}

#[test]
fn test_video_rollover_epoch_keeps_monotonic() {
    let mut clock = VideoClock::new();
    assert_eq!(clock.normalize(u32::MAX - 50), 0);
    // Backward jump > half the 32-bit space: one rollover. The delta from
    // the anchor is 100 + 51 = 151 (u32::MAX - 50 == 2^32 - 51).
    assert_eq!(clock.normalize(100), 151);
    // The next frame keeps measuring from the anchor: 183 + 51 = 234.
    assert_eq!(clock.normalize(183), 234);
}

// ---- Task 7: push workers, ring policy, and heartbeat ---------------------

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use crate::ring::{Ring, RingFrame, VD_FRAME_TYPE_I, VD_FRAME_TYPE_P, VD_SHM_SLOT_DATA_SIZE};
use crate::server::FrameNotifier;

static PATH_COUNTER: AtomicU32 = AtomicU32::new(0);

fn unique_temp_path(tag: &str, extension: &str) -> PathBuf {
    let count = PATH_COUNTER.fetch_add(1, Ordering::Relaxed);
    let name = format!("vd-push-{tag}-{}-{count}.{extension}", std::process::id());
    std::env::temp_dir().join(name)
}

fn test_ring(tag: &str) -> Arc<Mutex<Ring>> {
    Arc::new(Mutex::new(
        Ring::create(&unique_temp_path(tag, "shm")).expect("create test ring"),
    ))
}

/// A scripted video source: returns the queued results in order. Once the
/// script runs out it parks forever - the wedged-worker case - so tests that
/// need a clean exit queue `SourceError::Closed` explicitly.
struct FakeSource {
    script: VecDeque<Result<VideoFrame, SourceError>>,
}

impl FakeSource {
    fn new(script: Vec<Result<VideoFrame, SourceError>>) -> Self {
        Self {
            script: script.into_iter().collect(),
        }
    }
}

/// A source that stays alive (returning Timeout) until the stop flag is set.
struct IdleSource;

impl VideoPushSource for IdleSource {
    fn poll_frame(&mut self, _timeout: Duration) -> Result<VideoFrame, SourceError> {
        std::thread::sleep(Duration::from_millis(1));
        Err(SourceError::Timeout)
    }
}

impl VideoPushSource for FakeSource {
    fn poll_frame(&mut self, _timeout: Duration) -> Result<VideoFrame, SourceError> {
        match self.script.pop_front() {
            Some(result) => result,
            None => {
                // Script exhausted: park like a worker stuck inside the SDK.
                loop {
                    std::thread::park();
                }
            }
        }
    }
}

fn frame(
    data_len: usize,
    timestamp_ms: u64,
    sequence: u64,
    intra: bool,
) -> Result<VideoFrame, SourceError> {
    Ok(VideoFrame {
        data: vec![0x5a; data_len],
        timestamp_ms,
        sequence,
        intra,
    })
}

fn closed() -> Result<VideoFrame, SourceError> {
    Err(SourceError::Closed)
}

/// A source that wedges inside its first poll after signalling `entered`,
/// so a test can wait until the worker is definitely stuck before stopping.
/// Stopping before the first poll is a clean stop, not a wedge: the worker
/// would observe the stop flag and exit without ever polling.
struct WedgeSource {
    entered_tx: Option<mpsc::Sender<()>>,
    // Held for the source's lifetime so `recv` blocks instead of returning
    // a disconnect error.
    _keep_sender: mpsc::Sender<()>,
    receiver: mpsc::Receiver<()>,
}

impl WedgeSource {
    fn new() -> (Self, mpsc::Receiver<()>) {
        let (entered_tx, entered_rx) = mpsc::channel();
        let (keep_sender, receiver) = mpsc::channel();
        (
            Self {
                entered_tx: Some(entered_tx),
                _keep_sender: keep_sender,
                receiver,
            },
            entered_rx,
        )
    }
}

impl VideoPushSource for WedgeSource {
    fn poll_frame(&mut self, _timeout: Duration) -> Result<VideoFrame, SourceError> {
        if let Some(tx) = self.entered_tx.take() {
            let _ = tx.send(());
        }
        // Blocks for the lifetime of the source: a wedged worker.
        let _ = self.receiver.recv();
        Err(SourceError::Closed)
    }
}

/// Fill the ring with `count` frames of one type, as a previous session or a
/// non-draining consumer would leave it.
fn fill_ring(ring: &Mutex<Ring>, count: u32, frame_type: u32) {
    let payload = vec![0x11u8; 32];
    let mut guard = ring.lock().unwrap_or_else(PoisonError::into_inner);
    for seq in 0..count {
        guard
            .write(&RingFrame {
                data: &payload,
                timestamp_ms: seq,
                seq_no: seq,
                frame_type,
                stream_id: STREAM_MAIN,
            })
            .expect("fill write");
    }
}

/// Drive one worker synchronously on this thread. The script must end with
/// `Closed` (or the source parks and the test hangs). Returns the anchor the
/// worker published, for the caller to assert on.
fn run_worker(
    ring: &Mutex<Ring>,
    stream_id: u32,
    script: Vec<Result<VideoFrame, SourceError>>,
) -> MainVideoAnchor {
    let anchor = MainVideoAnchor::new();
    let frames = FrameNotifier::new();
    // Below 300 pushes the worker never writes the heartbeat; the path is
    // still exercised for its no-write guarantee.
    let heartbeat = unique_temp_path("hb", "txt");
    let stop = AtomicBool::new(false);
    let mut source = FakeSource::new(script);
    run_video_worker(
        stream_id,
        &stop,
        &mut source,
        ring,
        &frames,
        &anchor,
        &heartbeat,
    );
    anchor
}

fn manager(ring: Arc<Mutex<Ring>>) -> PushManager {
    PushManager::new(ring, FrameNotifier::new())
}

#[test]
fn test_no_data_action_matches_c_policy() {
    // C: warn every 200 no-data polls, fatal at 6000 (~30 s at 5 ms polls).
    assert_eq!(no_data_action(0), NoDataAction::Continue);
    assert_eq!(no_data_action(199), NoDataAction::Continue);
    assert_eq!(no_data_action(200), NoDataAction::Warn);
    assert_eq!(no_data_action(399), NoDataAction::Continue);
    assert_eq!(no_data_action(400), NoDataAction::Warn);
    assert_eq!(no_data_action(5999), NoDataAction::Continue);
    assert_eq!(no_data_action(6000), NoDataAction::Exit);
    assert_eq!(no_data_action(u64::MAX), NoDataAction::Exit);
}

#[test]
fn test_heartbeat_only_due_for_main_every_300_frames() {
    assert!(!heartbeat_due(0, 0));
    assert!(!heartbeat_due(0, 299));
    assert!(heartbeat_due(0, 300));
    assert!(heartbeat_due(0, 600));
    // The sub stream never drives liveness (C: stream_id == 0 only).
    assert!(!heartbeat_due(1, 300));
}

#[test]
fn test_write_heartbeat_rejects_symlink_and_non_regular_paths() {
    // O_NOFOLLOW refuses the /proc/self/exe symlink, and the fstat check
    // refuses /dev/null; neither call may touch the target or panic.
    write_heartbeat(Path::new("/proc/self/exe"), 1);
    write_heartbeat(Path::new("/dev/null"), 1);
    assert!(std::fs::metadata("/dev/null").is_ok());
}

#[test]
fn test_write_heartbeat_writes_and_rewrites_the_count() {
    let path = unique_temp_path("hb", "txt");
    write_heartbeat(&path, 42);
    assert_eq!(std::fs::read_to_string(&path).unwrap().trim(), "42");
    // Each write truncates: the file always holds the latest count.
    write_heartbeat(&path, 300);
    assert_eq!(std::fs::read_to_string(&path).unwrap().trim(), "300");
    // A non-regular path (a directory here) is skipped silently, never panics.
    let dir = unique_temp_path("hb-dir", "txt");
    std::fs::create_dir_all(&dir).unwrap();
    write_heartbeat(&dir, 1);
    // An unwritable path is skipped silently too.
    write_heartbeat(
        std::path::Path::new("/nonexistent-vd-test-dir/vd_heartbeat"),
        1,
    );
}

#[test]
fn test_main_video_anchor_set_get_clear() {
    let anchor = MainVideoAnchor::new();
    assert_eq!(anchor.get(), None);
    anchor.set(1234);
    assert_eq!(anchor.get(), Some(1234));
    anchor.set(5678);
    assert_eq!(anchor.get(), Some(5678));
    anchor.clear();
    assert_eq!(anchor.get(), None);
}

#[test]
fn test_worker_writes_normalized_timestamps_and_anchors_main() {
    let ring = test_ring("worker-basic");
    let anchor = run_worker(
        &ring,
        STREAM_MAIN,
        vec![
            frame(64, 5000, 10, true),
            frame(64, 5200, 11, false),
            closed(),
        ],
    );
    // The main slot anchors on the first raw timestamp (C: first_timestamp_ms).
    assert_eq!(anchor.get(), Some(5000));
    let guard = ring.lock().unwrap_or_else(PoisonError::into_inner);
    assert_eq!(guard.header().write_seq, 2);
    // First frame publishes 0 (the anchor); the second is raw minus anchor.
    let first = guard.slot(0).unwrap();
    assert_eq!(first.timestamp_ms, 0);
    assert_eq!(first.frame_type, VD_FRAME_TYPE_I);
    assert_eq!(first.seq_no, 10);
    assert_eq!(first.stream_id, STREAM_MAIN);
    let second = guard.slot(1).unwrap();
    assert_eq!(second.timestamp_ms, 200);
    assert_eq!(second.frame_type, VD_FRAME_TYPE_P);
    assert_eq!(second.seq_no, 11);
}

#[test]
fn test_worker_sub_slot_does_not_touch_the_anchor() {
    let ring = test_ring("worker-sub");
    let anchor = run_worker(&ring, STREAM_SUB, vec![frame(32, 9999, 1, false), closed()]);
    assert_eq!(anchor.get(), None);
    assert_eq!(
        ring.lock()
            .unwrap_or_else(PoisonError::into_inner)
            .header()
            .write_seq,
        1
    );
}

#[test]
fn test_i_frame_evicts_oldest_pframe_on_full_ring() {
    let ring = test_ring("evict-i");
    fill_ring(&ring, 8, VD_FRAME_TYPE_P);
    run_worker(
        &ring,
        STREAM_MAIN,
        vec![frame(64, 100, 100, true), closed()],
    );
    let guard = ring.lock().unwrap_or_else(PoisonError::into_inner);
    let hdr = guard.header();
    assert_eq!(hdr.overflow_count, 1);
    assert_eq!(hdr.eviction_count, 1);
    assert_eq!(hdr.dropped_count, 0);
    // The evicted P slot was reused for the I frame.
    assert_eq!(hdr.write_seq, 9);
    assert_eq!(hdr.read_seq, 1);
    let slot = guard.slot(0).unwrap();
    assert_eq!(slot.frame_type, VD_FRAME_TYPE_I);
    assert_eq!(slot.seq_no, 100);
}

#[test]
fn test_p_frame_is_dropped_and_counted_on_full_ring() {
    let ring = test_ring("drop-p");
    fill_ring(&ring, 8, VD_FRAME_TYPE_P);
    run_worker(
        &ring,
        STREAM_SUB,
        vec![frame(64, 100, 100, false), closed()],
    );
    let hdr = ring.lock().unwrap_or_else(PoisonError::into_inner).header();
    assert_eq!(hdr.overflow_count, 1);
    assert_eq!(hdr.dropped_count, 1);
    assert_eq!(hdr.eviction_count, 0);
    // Nothing was written: a refused write does not advance write_seq.
    assert_eq!(hdr.write_seq, 8);
}

#[test]
fn test_i_frame_is_silently_dropped_when_nothing_is_evictable() {
    let ring = test_ring("drop-i");
    fill_ring(&ring, 8, VD_FRAME_TYPE_I);
    run_worker(
        &ring,
        STREAM_MAIN,
        vec![frame(64, 100, 100, true), closed()],
    );
    let hdr = ring.lock().unwrap_or_else(PoisonError::into_inner).header();
    // One overflow, but no P frame to evict: silent drop, no drop counter,
    // no drop notification (C: the I-frame branch skips the drop notify).
    assert_eq!(hdr.overflow_count, 1);
    assert_eq!(hdr.eviction_count, 0);
    assert_eq!(hdr.dropped_count, 0);
    assert_eq!(hdr.write_seq, 8);
}

#[test]
fn test_too_large_frame_is_skipped_silently() {
    let ring = test_ring("too-large");
    run_worker(
        &ring,
        STREAM_MAIN,
        vec![
            frame(VD_SHM_SLOT_DATA_SIZE + 1, 100, 1, true),
            frame(64, 200, 2, false),
            closed(),
        ],
    );
    let guard = ring.lock().unwrap_or_else(PoisonError::into_inner);
    let hdr = guard.header();
    // The oversized frame never reaches the ring: no counters, no write.
    assert_eq!(hdr.overflow_count, 0);
    assert_eq!(hdr.dropped_count, 0);
    assert_eq!(hdr.write_seq, 1); // only the second, valid frame
    assert_eq!(guard.slot(0).unwrap().seq_no, 2);
}

#[test]
fn test_start_stop_lifecycle_and_idempotent_start() {
    let ring = test_ring("lifecycle");
    let mut mgr = manager(ring.clone());
    assert_eq!(mgr.slot_status(STREAM_MAIN), SlotStatus::Free);
    mgr.start_video(STREAM_MAIN, Box::new(IdleSource)).unwrap();
    assert_eq!(mgr.slot_status(STREAM_MAIN), SlotStatus::Active);
    // Starting an active slot is a no-op success (C: already active, ignoring).
    mgr.start_video(STREAM_MAIN, Box::new(IdleSource)).unwrap();
    assert!(mgr.stop_slot(STREAM_MAIN).is_ok());
    assert_eq!(mgr.slot_status(STREAM_MAIN), SlotStatus::Free);
    // Stopping an unknown stream id is a no-op success (C: out of range).
    assert!(mgr.stop_slot(99).is_ok());
    assert!(!mgr.any_join_pending());
}

#[test]
fn test_finished_worker_is_reaped_and_restart_runs() {
    let ring = test_ring("reap");
    let mut mgr = manager(ring.clone());
    mgr.start_video(STREAM_MAIN, Box::new(FakeSource::new(vec![closed()])))
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(1);
    while mgr.slot_status(STREAM_MAIN) != SlotStatus::Free {
        assert!(
            Instant::now() < deadline,
            "slot stayed active after worker closed"
        );
        std::thread::sleep(Duration::from_millis(1));
    }
    // The slot is free again; a new start must actually spawn and publish.
    mgr.start_video(
        STREAM_MAIN,
        Box::new(FakeSource::new(vec![frame(64, 100, 7, false), closed()])),
    )
    .unwrap();
    let deadline = Instant::now() + Duration::from_secs(1);
    loop {
        let wrote = ring
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .header()
            .write_seq;
        if wrote >= 1 {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "restarted worker did not publish"
        );
        std::thread::sleep(Duration::from_millis(1));
    }
    let guard = ring.lock().unwrap_or_else(PoisonError::into_inner);
    assert_eq!(guard.slot(0).expect("slot written").seq_no, 7);
    drop(guard);
    assert!(mgr.stop_slot(STREAM_MAIN).is_ok());
}

#[test]
fn test_start_resets_ring_only_when_no_other_slot_is_active() {
    let ring = test_ring("reset-policy");
    let mut mgr = manager(ring.clone());
    fill_ring(&ring, 3, VD_FRAME_TYPE_P);
    assert_eq!(
        ring.lock()
            .unwrap_or_else(PoisonError::into_inner)
            .header()
            .write_seq,
        3
    );
    // First activation: the ring resets (C: any_other_active check).
    mgr.start_video(STREAM_MAIN, Box::new(FakeSource::new(vec![closed()])))
        .unwrap();
    assert_eq!(
        ring.lock()
            .unwrap_or_else(PoisonError::into_inner)
            .header()
            .write_seq,
        0
    );
    // Second activation with main still active: no reset.
    fill_ring(&ring, 2, VD_FRAME_TYPE_P);
    mgr.start_video(STREAM_SUB, Box::new(FakeSource::new(vec![closed()])))
        .unwrap();
    assert_eq!(
        ring.lock()
            .unwrap_or_else(PoisonError::into_inner)
            .header()
            .write_seq,
        2
    );
    assert!(mgr.stop_all().is_ok());
}

#[test]
fn test_wedged_worker_refuses_restart_and_reports_join_failure() {
    let ring = test_ring("wedge");
    let mut mgr =
        PushManager::with_join_timeout(ring, FrameNotifier::new(), Duration::from_millis(50));
    // The worker wedges inside its first poll; wait until it is definitely
    // stuck before stopping (a stop before the first poll is a clean stop).
    let (source, entered_rx) = WedgeSource::new();
    mgr.start_video(STREAM_MAIN, Box::new(source)).unwrap();
    entered_rx.recv().expect("worker entered the wedge");
    assert_eq!(mgr.slot_status(STREAM_MAIN), SlotStatus::Active);
    // The join times out: the worker is detached and the slot is join-pending.
    assert!(mgr.stop_slot(STREAM_MAIN).is_err());
    assert_eq!(mgr.slot_status(STREAM_MAIN), SlotStatus::JoinPending);
    assert!(mgr.any_join_pending());
    // Restarting the wedged slot is refused (C: unjoined worker, refusing).
    assert!(matches!(
        mgr.start_video(STREAM_MAIN, Box::new(FakeSource::new(vec![]))),
        Err(StartError::JoinPending)
    ));
    // stop_all reports the failure through the wedged slot.
    assert!(mgr.stop_all().is_err());
    // A healthy slot still starts and stops normally.
    mgr.start_video(STREAM_SUB, Box::new(FakeSource::new(vec![closed()])))
        .unwrap();
    assert!(mgr.stop_slot(STREAM_SUB).is_ok());
}
