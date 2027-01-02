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
