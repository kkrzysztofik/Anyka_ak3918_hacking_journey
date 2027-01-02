//! Host tests for the event-sound parser, path rules, sample conversion,
//! and the one-at-a-time busy guard. No hardware is touched: playback
//! itself is the camera probe.

use super::*;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

/// Build a `CMD_AUDIO_PLAY` payload: rate/ch/volume u32s, then the
/// NUL-terminated path bytes.
fn play_payload(rate: u32, channels: u32, volume: i32, path: &[u8]) -> Vec<u8> {
    let mut payload = Vec::new();
    payload.extend_from_slice(&rate.to_le_bytes());
    payload.extend_from_slice(&channels.to_le_bytes());
    payload.extend_from_slice(&volume.to_le_bytes());
    payload.extend_from_slice(&(path.len() as u32).to_le_bytes());
    payload.extend_from_slice(path);
    payload
}

/// A valid clip path with its NUL terminator.
fn clip_path(name: &str) -> Vec<u8> {
    format!("/mnt/anyka_hack/{name}\0").into_bytes()
}

#[test]
fn test_play_req_rejects_short_payload() {
    assert!(matches!(parse_play_req(&[]), Err(SoundError::TooShort)));
    let payload = play_payload(16000, 1, 3, &clip_path("a.pcm"));
    // A header truncated mid-field is too short; a request missing its last
    // path byte overruns the declared path length instead (C checks the
    // declared length against the request before inspecting the bytes).
    assert!(matches!(
        parse_play_req(&payload[..15]),
        Err(SoundError::TooShort)
    ));
    assert!(matches!(
        parse_play_req(&payload[..payload.len() - 1]),
        Err(SoundError::BadPathLen(_))
    ));
}

#[test]
fn test_play_req_rejects_zero_rate() {
    let payload = play_payload(0, 1, 3, &clip_path("a.pcm"));
    assert!(matches!(
        parse_play_req(&payload),
        Err(SoundError::ZeroRate)
    ));
}

#[test]
fn test_play_req_volume_clamps_like_c() {
    // C casts the wire u32 to int, then clamps: negatives become 0 and
    // anything above the DAC maximum becomes 6.
    for (raw, expected) in [
        (-1i32, 0i32),
        (i32::MIN, 0),
        (7, 6),
        (99, 6),
        (0, 0),
        (6, 6),
        (3, 3),
    ] {
        let payload = play_payload(16000, 1, raw, &clip_path("a.pcm"));
        let request = parse_play_req(&payload).expect("valid payload");
        assert_eq!(request.volume, expected, "volume {raw}");
    }
    // The wire field is unsigned: 0xFFFF_FFFF reads as -1 and clamps to 0.
    let mut payload = play_payload(16000, 1, 0, &clip_path("a.pcm"));
    payload[8..12].copy_from_slice(&u32::MAX.to_le_bytes());
    assert_eq!(parse_play_req(&payload).expect("valid").volume, 0);
}

#[test]
fn test_play_req_path_length_rules() {
    // path_len 0.
    let payload = play_payload(16000, 1, 3, &[]);
    assert!(matches!(
        parse_play_req(&payload),
        Err(SoundError::BadPathLen(0))
    ));
    // path_len above SOUND_PATH_MAX.
    let payload = play_payload(16000, 1, 3, &clip_path("a.pcm"));
    let mut overrun = payload.clone();
    overrun[12..16].copy_from_slice(&((SOUND_PATH_MAX as u32) + 1).to_le_bytes());
    assert!(matches!(
        parse_play_req(&overrun),
        Err(SoundError::BadPathLen(_))
    ));
    // path_len overrunning the request: a lying length can never overread.
    let mut lying = payload;
    lying[12..16].copy_from_slice(&1024u32.to_le_bytes());
    assert!(matches!(
        parse_play_req(&lying),
        Err(SoundError::BadPathLen(_))
    ));
    // Missing NUL terminator: the sender must NUL-terminate.
    let no_nul = play_payload(16000, 1, 3, b"/mnt/anyka_hack/a.pcm");
    assert!(matches!(
        parse_play_req(&no_nul),
        Err(SoundError::MissingNul)
    ));
}

#[test]
fn test_validate_path_bytes_rules() {
    assert!(matches!(
        validate_path_bytes(b"rel.pcm"),
        Err(SoundError::RelativePath)
    ));
    assert!(matches!(
        validate_path_bytes(b"/mnt/anyka_hack/../x"),
        Err(SoundError::PathEscape)
    ));
    assert!(matches!(
        validate_path_bytes(b"/mnt/anyka_hack/d/.."),
        Err(SoundError::PathEscape)
    ));
    assert!(matches!(
        validate_path_bytes(b"/tmp/x.pcm"),
        Err(SoundError::OutsidePayloadTree)
    ));
    assert!(validate_path_bytes(b"/mnt/anyka_hack/x.pcm").is_ok());
    // A "/.." inside a longer suffix is not the trailing form.
    assert!(validate_path_bytes(b"/mnt/anyka_hack/x..y").is_ok());
}

#[test]
fn test_play_req_path_rules() {
    let cases: [(Vec<u8>, SoundError); 4] = [
        (b"tmp/a.pcm\0".to_vec(), SoundError::RelativePath),
        (
            b"/mnt/anyka_hack/../etc/x.pcm\0".to_vec(),
            SoundError::PathEscape,
        ),
        (b"/mnt/anyka_hack/dir/..\0".to_vec(), SoundError::PathEscape),
        (b"/tmp/x.pcm\0".to_vec(), SoundError::OutsidePayloadTree),
    ];
    for (path, expected) in cases {
        let payload = play_payload(16000, 1, 3, &path);
        assert_eq!(parse_play_req(&payload), Err(expected), "{path:?}");
    }
}

#[test]
fn test_play_req_accepts_valid_clip() {
    let payload = play_payload(8000, 2, 4, &clip_path("sub/beep.pcm"));
    let request = parse_play_req(&payload).expect("valid");
    assert_eq!(request.sample_rate, 8000);
    assert_eq!(request.channel_num, 2);
    assert_eq!(request.volume, 4);
    assert_eq!(request.path, Path::new("/mnt/anyka_hack/sub/beep.pcm"));
}

#[test]
fn test_play_req_embedded_nul_truncates_like_c() {
    // C validates the NUL-terminated copy, so an embedded NUL truncates
    // the path rather than failing the request.
    let path = b"/mnt/anyka_hack/a\0garbage\0";
    let payload = play_payload(16000, 1, 3, path);
    let request = parse_play_req(&payload).expect("valid");
    assert_eq!(request.path, Path::new("/mnt/anyka_hack/a"));
}

#[test]
fn test_le_pairs_to_i16_is_little_endian_and_drops_odd_tail() {
    // chunks_exact drops the trailing odd byte; pairs are little-endian.
    assert_eq!(
        le_pairs_to_i16(&[0x00, 0x01, 0xFE, 0xFF, 0x7F]),
        vec![0x0100i16, -2i16]
    );
    assert!(le_pairs_to_i16(&[]).is_empty());
    assert!(le_pairs_to_i16(&[0x01]).is_empty());
}

#[test]
fn test_busy_guard_transitions() {
    // The handler claims the guard with a compare-exchange before spawning
    // and clears it last; a second claim while held must fail.
    let busy = AtomicBool::new(false);
    assert!(
        busy.compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
    );
    assert!(
        busy.compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
    );
    assert!(busy.load(Ordering::Acquire));
    busy.store(false, Ordering::Release);
    assert!(
        busy.compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
    );
}
