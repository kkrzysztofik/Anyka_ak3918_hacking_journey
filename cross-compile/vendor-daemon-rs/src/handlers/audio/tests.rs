//! Host tests for the audio handlers: token bookkeeping, payload validation,
//! and the sound-play guard transitions. No audio hardware is opened: every
//! path that would touch a device is rejected by validation before it gets
//! there, and the real `Ai`/`AacEncoder`/`Ao` failure paths are exercised by
//! the camera probe.

use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};

use super::*;
use crate::backend::Backend;
use crate::protocol::*;
use crate::ring::Ring;
use crate::server::{CommandContext, CommandHandler, CommandOutcome, FrameNotifier};

static COUNTER: AtomicU32 = AtomicU32::new(0);

/// A fresh `CommandContext` over a temp ring file (never deleted).
fn test_context(tag: &str) -> CommandContext {
    let n = COUNTER.fetch_add(1, Ordering::SeqCst);
    let ring_path = PathBuf::from(format!(
        "/tmp/vd-audio-test-{}-{}-{}.shm",
        std::process::id(),
        tag,
        n
    ));
    let ring = Ring::create(&ring_path).expect("ring create");
    CommandContext {
        ring: Arc::new(Mutex::new(ring)),
        frames: FrameNotifier::new(),
    }
}

/// Split a [`CommandOutcome`] into its reply parts.
fn reply_of(outcome: CommandOutcome) -> (i32, Vec<u8>) {
    match outcome {
        CommandOutcome::Reply { status, payload } => (status, payload),
        other => panic!("expected a reply, got {other:?}"),
    }
}

/// Build an `AI_OPEN` payload: rate/bits/channels u32s.
fn ai_payload(rate: u32, bits: u32, channels: u32) -> Vec<u8> {
    let mut payload = Vec::new();
    payload.extend_from_slice(&rate.to_le_bytes());
    payload.extend_from_slice(&bits.to_le_bytes());
    payload.extend_from_slice(&channels.to_le_bytes());
    payload
}

/// Build an `AENC_OPEN` payload: rate/ch/bits/type i32s.
fn aenc_payload(rate: u32, channels: u32, bits: u32, kind: i32) -> Vec<u8> {
    let mut payload = Vec::new();
    payload.extend_from_slice(&rate.to_le_bytes());
    payload.extend_from_slice(&channels.to_le_bytes());
    payload.extend_from_slice(&bits.to_le_bytes());
    payload.extend_from_slice(&kind.to_le_bytes());
    payload
}

/// Build an `AUDIO_START_PUSH` payload: rate/ch/interval u32s.
fn start_payload(rate: u32, channels: u32, interval: u32) -> Vec<u8> {
    let mut payload = Vec::new();
    payload.extend_from_slice(&rate.to_le_bytes());
    payload.extend_from_slice(&channels.to_le_bytes());
    payload.extend_from_slice(&interval.to_le_bytes());
    payload
}

#[test]
fn test_ai_open_registers_token_and_close_removes_it() {
    let ctx = test_context("ai-bookkeeping");
    let mut backend = Backend::new(ctx.clone());
    let (status, payload) = reply_of(backend.handle(&ctx, CMD_AI_OPEN, &ai_payload(16000, 16, 1)));
    assert_eq!(status, STATUS_OK);
    let token = u64::from_le_bytes(payload[..8].try_into().expect("token"));
    assert!(backend.last_error.is_none());
    // The token resolves as an Ai object with the requested parameters.
    {
        let BackendObject::Ai(ai) = backend
            .objects
            .resolve(token, ObjectKind::Ai)
            .expect("Ai resolve")
        else {
            panic!("expected an Ai object");
        };
        assert_eq!(ai.sample_rate, 16000);
        assert_eq!(ai.sample_bits, 16);
        assert_eq!(ai.channels, 1);
    }
    // Close removes it; a second close is stale.
    let close = |b: &mut Backend| reply_of(b.handle(&ctx, CMD_AI_CLOSE, &token.to_le_bytes()));
    assert_eq!(close(&mut backend).0, STATUS_OK);
    assert_eq!(close(&mut backend).0, VD_STATUS_STALE_EPOCH);
}

#[test]
fn test_ai_open_rejects_invalid_parameters() {
    let ctx = test_context("ai-invalid");
    let mut backend = Backend::new(ctx.clone());
    // Too short.
    assert_eq!(
        reply_of(backend.handle(&ctx, CMD_AI_OPEN, &[0u8; 8])).0,
        STATUS_ERROR
    );
    // 24-bit samples are not supported by the SDK.
    assert_eq!(
        reply_of(backend.handle(&ctx, CMD_AI_OPEN, &ai_payload(16000, 24, 1))).0,
        STATUS_ERROR
    );
    // Out-of-range rate and channels.
    assert_eq!(
        reply_of(backend.handle(&ctx, CMD_AI_OPEN, &ai_payload(7999, 16, 1))).0,
        STATUS_ERROR
    );
    assert_eq!(
        reply_of(backend.handle(&ctx, CMD_AI_OPEN, &ai_payload(64001, 16, 1))).0,
        STATUS_ERROR
    );
    assert_eq!(
        reply_of(backend.handle(&ctx, CMD_AI_OPEN, &ai_payload(16000, 16, 0))).0,
        STATUS_ERROR
    );
    assert_eq!(
        reply_of(backend.handle(&ctx, CMD_AI_OPEN, &ai_payload(16000, 16, 3))).0,
        STATUS_ERROR
    );
    // None of these failures are hardware errors: nothing is recorded.
    assert!(backend.last_error.is_none());
}

#[test]
fn test_ai_volume_commands_are_noops() {
    let ctx = test_context("ai-volume");
    let mut backend = Backend::new(ctx.clone());
    // Both commands answer STATUS_OK for any payload (C no-ops).
    assert_eq!(
        reply_of(backend.handle(&ctx, CMD_AI_SET_ADC_VOLUME, &[])).0,
        STATUS_OK
    );
    assert_eq!(
        reply_of(backend.handle(&ctx, CMD_AI_SET_ASLC_VOLUME, &[1, 2, 3, 4])).0,
        STATUS_OK
    );
}

#[test]
fn test_aenc_open_bookkeeping_and_set_attr() {
    let ctx = test_context("aenc-bookkeeping");
    let mut backend = Backend::new(ctx.clone());
    let (status, payload) =
        reply_of(backend.handle(&ctx, CMD_AENC_OPEN, &aenc_payload(16000, 1, 16, 0)));
    assert_eq!(status, STATUS_OK);
    let token = u64::from_le_bytes(payload[..8].try_into().expect("token"));
    {
        let BackendObject::Aenc(aenc) = backend
            .objects
            .resolve(token, ObjectKind::Aenc)
            .expect("Aenc resolve")
        else {
            panic!("expected an Aenc object");
        };
        assert_eq!(aenc.sample_rate, 16000);
        assert_eq!(aenc.channels, 1);
        assert_eq!(aenc.sample_bits, 16);
        assert_eq!(aenc.encoder_type, 0);
        // No header mode set yet (C: set via AENC_SET_ATTR only).
        assert_eq!(aenc.aac_head, None);
    }
    // AENC_SET_ATTR: u64 token + one raw i32; the value is stored as-is.
    let mut attr = token.to_le_bytes().to_vec();
    attr.extend_from_slice(&2i32.to_le_bytes());
    assert_eq!(
        reply_of(backend.handle(&ctx, CMD_AENC_SET_ATTR, &attr)).0,
        STATUS_OK
    );
    {
        let BackendObject::Aenc(aenc) = backend
            .objects
            .resolve(token, ObjectKind::Aenc)
            .expect("Aenc resolve")
        else {
            panic!("expected an Aenc object");
        };
        assert_eq!(aenc.aac_head, Some(2));
    }
    // Set-attr on a closed token is stale.
    assert_eq!(
        reply_of(backend.handle(&ctx, CMD_AENC_CLOSE, &token.to_le_bytes())).0,
        STATUS_OK
    );
    assert_eq!(
        reply_of(backend.handle(&ctx, CMD_AENC_SET_ATTR, &attr)).0,
        VD_STATUS_STALE_EPOCH
    );
}

#[test]
fn test_aenc_open_rejects_invalid_parameters() {
    let ctx = test_context("aenc-invalid");
    let mut backend = Backend::new(ctx.clone());
    assert_eq!(
        reply_of(backend.handle(&ctx, CMD_AENC_OPEN, &[0u8; 8])).0,
        STATUS_ERROR
    );
    assert_eq!(
        reply_of(backend.handle(&ctx, CMD_AENC_OPEN, &aenc_payload(16000, 1, 8, 0))).0,
        STATUS_ERROR
    );
    assert_eq!(
        reply_of(backend.handle(&ctx, CMD_AENC_OPEN, &aenc_payload(16000, 1, 24, 0))).0,
        STATUS_ERROR
    );
    // 44000 Hz has no vendor default bitrate: the config validation fails.
    assert_eq!(
        reply_of(backend.handle(&ctx, CMD_AENC_OPEN, &aenc_payload(44000, 1, 16, 0))).0,
        STATUS_ERROR
    );
    assert_eq!(
        reply_of(backend.handle(&ctx, CMD_AENC_OPEN, &aenc_payload(16000, 3, 16, 0))).0,
        STATUS_ERROR
    );
    assert!(backend.last_error.is_none());
    // Any encoder type value is accepted (SDK accepts all three).
    assert_eq!(
        reply_of(backend.handle(&ctx, CMD_AENC_OPEN, &aenc_payload(16000, 1, 16, 2))).0,
        STATUS_OK
    );
}

#[test]
fn test_audio_start_push_rejects_invalid_parameters_without_hw() {
    let ctx = test_context("start-invalid");
    let mut backend = Backend::new(ctx.clone());
    // Too short / out-of-range fields never reach the hardware.
    assert_eq!(
        reply_of(backend.handle(&ctx, CMD_AUDIO_START_PUSH, &[0u8; 8])).0,
        STATUS_ERROR
    );
    assert_eq!(
        reply_of(backend.handle(&ctx, CMD_AUDIO_START_PUSH, &start_payload(7999, 1, 100))).0,
        STATUS_ERROR
    );
    assert_eq!(
        reply_of(backend.handle(&ctx, CMD_AUDIO_START_PUSH, &start_payload(16000, 0, 100))).0,
        STATUS_ERROR
    );
    assert_eq!(
        reply_of(backend.handle(&ctx, CMD_AUDIO_START_PUSH, &start_payload(16000, 3, 100))).0,
        STATUS_ERROR
    );
    assert_eq!(
        reply_of(backend.handle(&ctx, CMD_AUDIO_START_PUSH, &start_payload(16000, 1, 9))).0,
        STATUS_ERROR
    );
    assert_eq!(
        reply_of(backend.handle(&ctx, CMD_AUDIO_START_PUSH, &start_payload(16000, 1, 201))).0,
        STATUS_ERROR
    );
    // 64000 Hz is a valid capture rate but has no AAC bitrate.
    assert_eq!(
        reply_of(backend.handle(&ctx, CMD_AUDIO_START_PUSH, &start_payload(64000, 1, 100))).0,
        STATUS_ERROR
    );
    assert_eq!(backend.push.slot_status(STREAM_AUDIO), SlotStatus::Free);
    assert!(backend.last_error.is_none());
}

#[test]
fn test_audio_start_push_is_idempotent_over_an_active_slot() {
    let ctx = test_context("start-active");
    let mut backend = Backend::new(ctx.clone());
    // Park an empty worker in the audio slot first (no hardware involved).
    backend
        .push
        .start_audio_slot(|stop| {
            while !stop.load(Ordering::Acquire) {
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
        })
        .expect("slot start");
    // With the slot already active a valid payload answers STATUS_OK without
    // touching hardware (C idempotence).
    assert_eq!(
        reply_of(backend.handle(&ctx, CMD_AUDIO_START_PUSH, &start_payload(16000, 1, 100))).0,
        STATUS_OK
    );
    assert!(backend.last_error.is_none());
    assert!(backend.push.stop_slot(STREAM_AUDIO).is_ok());
}

#[test]
fn test_audio_stop_push_answers_ok_and_frees_the_slot() {
    let ctx = test_context("stop-push");
    let mut backend = Backend::new(ctx.clone());
    // Nothing started: the stop is a no-op success (C).
    assert_eq!(
        reply_of(backend.handle(&ctx, CMD_AUDIO_STOP_PUSH, &[])).0,
        STATUS_OK
    );
    // Park a live worker; stop frees the slot regardless of payload.
    backend
        .push
        .start_audio_slot(|stop| {
            while !stop.load(Ordering::Acquire) {
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
        })
        .expect("slot start");
    assert_eq!(backend.push.slot_status(STREAM_AUDIO), SlotStatus::Active);
    assert_eq!(
        reply_of(backend.handle(&ctx, CMD_AUDIO_STOP_PUSH, &[7u8; 4])).0,
        STATUS_OK
    );
    assert_eq!(backend.push.slot_status(STREAM_AUDIO), SlotStatus::Free);
}

#[test]
fn test_audio_play_rejects_malformed_payloads() {
    let ctx = test_context("play-malformed");
    let mut backend = Backend::new(ctx.clone());
    assert_eq!(
        reply_of(backend.handle(&ctx, CMD_AUDIO_PLAY, &[0u8; 4])).0,
        STATUS_ERROR
    );
    assert_eq!(
        reply_of(backend.handle(&ctx, CMD_AUDIO_PLAY, &[0u8; 16])).0,
        STATUS_ERROR
    );
    // Path length zero.
    let mut payload = vec![0u8; 16];
    payload[12..16].copy_from_slice(&0u32.to_le_bytes());
    assert_eq!(
        reply_of(backend.handle(&ctx, CMD_AUDIO_PLAY, &payload)).0,
        STATUS_ERROR
    );
    // Path length beyond the request.
    payload[12..16].copy_from_slice(&999u32.to_le_bytes());
    assert_eq!(
        reply_of(backend.handle(&ctx, CMD_AUDIO_PLAY, &payload)).0,
        STATUS_ERROR
    );
    // Missing NUL terminator.
    let mut payload = vec![0u8; 16 + 5];
    payload[12..16].copy_from_slice(&5u32.to_le_bytes());
    payload[16..].copy_from_slice(b"a.pcm");
    assert_eq!(
        reply_of(backend.handle(&ctx, CMD_AUDIO_PLAY, &payload)).0,
        STATUS_ERROR
    );
    // Relative path.
    let mut payload = vec![0u8; 16 + 10];
    payload[12..16].copy_from_slice(&10u32.to_le_bytes());
    payload[16..].copy_from_slice(b"sound.pcm\0");
    assert_eq!(
        reply_of(backend.handle(&ctx, CMD_AUDIO_PLAY, &payload)).0,
        STATUS_ERROR
    );
    // Outside the payload tree.
    let mut payload = vec![0u8; 16 + 12];
    payload[12..16].copy_from_slice(&12u32.to_le_bytes());
    payload[16..].copy_from_slice(b"/etc/passwd\0");
    assert_eq!(
        reply_of(backend.handle(&ctx, CMD_AUDIO_PLAY, &payload)).0,
        STATUS_ERROR
    );
    // Zero sample rate.
    let mut payload = vec![0u8; 16 + 18];
    payload[0..4].copy_from_slice(&0u32.to_le_bytes());
    payload[12..16].copy_from_slice(&18u32.to_le_bytes());
    payload[16..].copy_from_slice(b"/mnt/anyka_hack/x\0");
    assert_eq!(
        reply_of(backend.handle(&ctx, CMD_AUDIO_PLAY, &payload)).0,
        STATUS_ERROR
    );
    assert!(backend.last_error.is_none());
}

#[test]
fn test_audio_play_reports_busy_while_a_clip_plays() {
    let ctx = test_context("play-busy");
    let mut backend = Backend::new(ctx.clone());
    // Hold the guard as if a worker were playing.
    backend.sound_busy.store(true, Ordering::SeqCst);
    let mut payload = vec![0u8; 16 + 18];
    payload[0..4].copy_from_slice(&16000u32.to_le_bytes());
    payload[12..16].copy_from_slice(&18u32.to_le_bytes());
    payload[16..].copy_from_slice(b"/mnt/anyka_hack/x\0");
    assert_eq!(
        reply_of(backend.handle(&ctx, CMD_AUDIO_PLAY, &payload)).0,
        VD_STATUS_BUSY
    );
    // The parse must still be valid; only the busy state answers differently.
    backend.sound_busy.store(false, Ordering::SeqCst);
}

#[test]
fn test_audio_play_reports_error_for_a_missing_clip() {
    let ctx = test_context("play-missing");
    let mut backend = Backend::new(ctx.clone());
    // A well-formed request for a clip that does not exist: the worker's
    // pre-open stat fails, and the handler reports STATUS_ERROR without
    // recording a daemon error (C: no log_error for a missing clip).
    let path = b"/mnt/anyka_hack/definitely-not-a-clip.pcm\0";
    let mut payload = Vec::new();
    payload.extend_from_slice(&16000u32.to_le_bytes());
    payload.extend_from_slice(&1u32.to_le_bytes());
    payload.extend_from_slice(&3u32.to_le_bytes());
    payload.extend_from_slice(&(path.len() as u32).to_le_bytes());
    payload.extend_from_slice(path);
    assert_eq!(
        reply_of(backend.handle(&ctx, CMD_AUDIO_PLAY, &payload)).0,
        STATUS_ERROR
    );
    assert!(backend.last_error.is_none());
}
