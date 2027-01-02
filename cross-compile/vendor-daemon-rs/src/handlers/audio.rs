//! Audio command handlers (Phase 6b Task 10).
//!
//! Ported from the C daemon's `handlers_audio.c`: the AI/AENC token commands
//! are bookkeeping only (no hardware opens here), `CMD_AUDIO_START_PUSH`
//! builds the live capture-and-encode chain, `CMD_AUDIO_STOP_PUSH` joins the
//! worker (whose chain teardown covers the hardware), and `CMD_AUDIO_PLAY`
//! hands validated clip requests to [`crate::sound`].
//!
//! Order of operations matches C: payload length checks first, then the slot
//! policy for the push command, then the SDK calls. Only failed SDK calls
//! are recorded in the daemon error cell; protocol rejections are not.

#[cfg(test)]
mod tests;

use std::sync::Arc;
use std::sync::atomic::Ordering;

use anyka_sdk::audio::aac::{AacConfig, AacEncoder};
use anyka_sdk::audio::{Ai, AiConfig, InputSource};

use crate::audio_push::AudioChain;
use crate::backend::{AencToken, AiToken, Backend, BackendObject};
use crate::handlers::decode;
use crate::object::ObjectKind;
use crate::protocol::{
    CMD_AUDIO_PLAY, CMD_AUDIO_START_PUSH, STATUS_ERROR, STATUS_OK, STREAM_AUDIO, VD_STATUS_BUSY,
    VD_STATUS_STALE_EPOCH,
};
use crate::push::SlotStatus;
use crate::server::{CommandContext, CommandOutcome};
use crate::sound::{self, SoundRequest};

/// A `STATUS_OK` reply with no payload.
fn ok_reply() -> CommandOutcome {
    CommandOutcome::Reply {
        status: STATUS_OK,
        payload: Vec::new(),
    }
}

/// A `STATUS_ERROR` reply with no payload.
fn error_reply() -> CommandOutcome {
    CommandOutcome::Reply {
        status: STATUS_ERROR,
        payload: Vec::new(),
    }
}

/// A `VD_STATUS_STALE_EPOCH` reply with no payload.
fn stale_reply() -> CommandOutcome {
    CommandOutcome::Reply {
        status: VD_STATUS_STALE_EPOCH,
        payload: Vec::new(),
    }
}

/// `CMD_AI_OPEN`: register capture parameters, response `[u64 token]`.
///
/// Wire: `[u32 rate][u32 bits][u32 channels]` = 12 bytes. Only 16-bit
/// samples are supported; the rate/channel ranges match `AiConfig`. No
/// hardware opens: the `Ai` handle is created by `CMD_AUDIO_START_PUSH`.
pub(crate) fn ai_open(backend: &mut Backend, payload: &[u8]) -> CommandOutcome {
    if payload.len() < 12 {
        return error_reply();
    }
    let (Some(rate), Some(bits), Some(channels)) = (
        decode::u32_at(payload, 0),
        decode::u32_at(payload, 4),
        decode::u32_at(payload, 8),
    ) else {
        return error_reply();
    };
    if bits != 16 || !(8000..=64000).contains(&rate) || !(1..=2).contains(&channels) {
        return error_reply();
    }
    match backend.objects.register(
        ObjectKind::Ai,
        BackendObject::Ai(AiToken {
            sample_rate: rate,
            sample_bits: bits,
            channels,
        }),
    ) {
        Ok(token) => CommandOutcome::Reply {
            status: STATUS_OK,
            payload: decode::token_payload(token),
        },
        // Table full is a precondition, not a hardware failure: C logs and
        // refuses without an error-cell entry.
        Err(_) => error_reply(),
    }
}

/// `CMD_AI_CLOSE`: wire `[u64 token]`; removes the AI token.
pub(crate) fn ai_close(backend: &mut Backend, payload: &[u8]) -> CommandOutcome {
    let Some(token) = decode::u64_at(payload, 0) else {
        return error_reply();
    };
    if backend.objects.resolve(token, ObjectKind::Ai).is_err() {
        return stale_reply();
    }
    match backend.objects.unregister(token, ObjectKind::Ai) {
        Some(_) => ok_reply(),
        None => stale_reply(),
    }
}

/// `CMD_AI_SET_ADC_VOLUME`/`CMD_AI_SET_ASLC_VOLUME`: OK no-ops for any
/// payload (C: the libre SDK has no export for either).
pub(crate) fn volume_noop(_backend: &mut Backend, _payload: &[u8]) -> CommandOutcome {
    ok_reply()
}

/// `CMD_AENC_OPEN`: register encoder parameters, response `[u64 token]`.
///
/// Wire: `[u32 rate][u32 channels][u32 bits][i32 type]` = 16 bytes — the
/// C wire order, not the SDK struct order. Validated through
/// [`AacConfig::new`] (supported rate list, 1..=2 channels); the encoder
/// type value is accepted as sent. No hardware opens here.
pub(crate) fn aenc_open(backend: &mut Backend, payload: &[u8]) -> CommandOutcome {
    if payload.len() < 16 {
        return error_reply();
    }
    let (Some(rate), Some(channels), Some(bits), Some(encoder_type)) = (
        decode::u32_at(payload, 0),
        decode::u32_at(payload, 4),
        decode::u32_at(payload, 8),
        decode::i32_at(payload, 12),
    ) else {
        return error_reply();
    };
    if bits != 16 || !(1..=2).contains(&channels) {
        return error_reply();
    }
    // Validation only: the rate list and channel count the vendor AAC
    // encoder accepts (44000 Hz has no vendor default bitrate).
    if AacConfig::new(rate, channels as u8).is_err() {
        return error_reply();
    }
    match backend.objects.register(
        ObjectKind::Aenc,
        BackendObject::Aenc(AencToken {
            sample_rate: rate,
            channels,
            sample_bits: bits,
            encoder_type,
            aac_head: None,
        }),
    ) {
        Ok(token) => CommandOutcome::Reply {
            status: STATUS_OK,
            payload: decode::token_payload(token),
        },
        Err(_) => error_reply(),
    }
}

/// `CMD_AENC_CLOSE`: wire `[u64 token]`; removes the AENC token.
pub(crate) fn aenc_close(backend: &mut Backend, payload: &[u8]) -> CommandOutcome {
    let Some(token) = decode::u64_at(payload, 0) else {
        return error_reply();
    };
    if backend.objects.resolve(token, ObjectKind::Aenc).is_err() {
        return stale_reply();
    }
    match backend.objects.unregister(token, ObjectKind::Aenc) {
        Some(_) => ok_reply(),
        None => stale_reply(),
    }
}

/// `CMD_AENC_SET_ATTR`: wire `[u64 token][i32 aac_head]` = 12 bytes.
///
/// C stores the raw wire value in the encoder attribute; the SDK's live
/// path uses raw AAC frames, so the value is bookkeeping only and is kept
/// as sent instead of being mapped onto an invented enum.
pub(crate) fn aenc_set_attr(backend: &mut Backend, payload: &[u8]) -> CommandOutcome {
    let Some(token) = decode::u64_at(payload, 0) else {
        return error_reply();
    };
    let Some(aac_head) = decode::i32_at(payload, 8) else {
        return error_reply();
    };
    let aenc = match backend.objects.resolve(token, ObjectKind::Aenc) {
        Ok(BackendObject::Aenc(aenc)) => aenc,
        // Unreachable: resolve validated the token kind.
        Ok(_) => return error_reply(),
        Err(_) => return stale_reply(),
    };
    aenc.aac_head = Some(aac_head);
    ok_reply()
}

/// `CMD_AUDIO_START_PUSH`: wire `[u32 rate][u32 channels][u32 interval_ms]`
/// = 12 bytes; starts the live audio push chain.
///
/// C order: length checks, then the slot policy (join-pending refuses, an
/// active slot is an idempotent OK), then the hardware. The chain opens in
/// the order AI capture, start, buffer clear, AAC encoder, and every failed
/// SDK call records the daemon error and cleans up in reverse order. The
/// worker owns the chain teardown on every stop path, so no stop path
/// leaves the ADC or the encoder open.
pub(crate) fn start_push(
    backend: &mut Backend,
    ctx: &CommandContext,
    payload: &[u8],
) -> CommandOutcome {
    if payload.len() < 12 {
        return error_reply();
    }
    let (Some(rate), Some(channels), Some(interval)) = (
        decode::u32_at(payload, 0),
        decode::u32_at(payload, 4),
        decode::u32_at(payload, 8),
    ) else {
        return error_reply();
    };
    // The client derives the interval (128/64/21 ms); the ADC frame timer
    // accepts 10..=200 ms and the rate must support AAC as well as capture.
    if !(8000..=64000).contains(&rate)
        || !(1..=2).contains(&channels)
        || !(10..=200).contains(&interval)
    {
        return error_reply();
    }
    let Ok(aac_config) = AacConfig::new(rate, channels as u8) else {
        return error_reply();
    };
    match backend.push.slot_status(STREAM_AUDIO) {
        SlotStatus::JoinPending => return error_reply(),
        SlotStatus::Active => return ok_reply(),
        SlotStatus::Free => {}
    }
    let mut ai_config = AiConfig::new(rate, channels as u8);
    ai_config.frame_interval_ms = interval as u16;
    ai_config.source = InputSource::Mic;
    let mut ai = match Ai::open(ai_config) {
        Ok(ai) => ai,
        Err(err) => {
            backend.record_error(CMD_AUDIO_START_PUSH, &err);
            return error_reply();
        }
    };
    if let Err(err) = ai.start() {
        backend.record_error(CMD_AUDIO_START_PUSH, &err);
        let _ = ai.stop();
        return error_reply();
    }
    if let Err(err) = ai.clear_buffer() {
        backend.record_error(CMD_AUDIO_START_PUSH, &err);
        let _ = ai.stop();
        return error_reply();
    }
    let encoder = match AacEncoder::new(aac_config) {
        Ok(encoder) => encoder,
        Err(err) => {
            backend.record_error(CMD_AUDIO_START_PUSH, &err);
            let _ = ai.stop();
            return error_reply();
        }
    };
    let mut chain = AudioChain::new(ai, encoder, channels as u8);
    let ring = Arc::clone(&ctx.ring);
    let frames = ctx.frames.clone();
    let anchor = backend.push.anchor();
    match backend.push.start_audio_slot(move |stop| {
        chain.run(&stop, &ring, &frames, &anchor, rate);
        // The worker owns the teardown on every stop path (C's
        // stop_audio_chain after the thread joins).
        chain.teardown();
    }) {
        Ok(()) => ok_reply(),
        Err(err) => {
            // A spawn failure drops the closure without running it, so
            // AudioChain's Drop already tore the hardware down in reverse
            // order.
            backend.record_error(CMD_AUDIO_START_PUSH, &err);
            error_reply()
        }
    }
}

/// `CMD_AUDIO_STOP_PUSH`: joins the audio worker; the payload is ignored.
///
/// The worker's chain teardown runs after the join, so the ADC and the
/// encoder are closed by the time this replies (design: no stop path
/// leaves audio hardware open).
pub(crate) fn stop_push(backend: &mut Backend, _payload: &[u8]) -> CommandOutcome {
    match backend.push.stop_slot(STREAM_AUDIO) {
        Ok(()) => ok_reply(),
        Err(_) => error_reply(),
    }
}

/// `CMD_AUDIO_PLAY`: parse the clip request and hand it to the sound worker.
///
/// C order: parse (malformed -> `STATUS_ERROR`), then the busy guard
/// (`VD_STATUS_BUSY` while a clip plays), then the spawn (failure clears
/// the guard and answers `STATUS_ERROR`). The regular-file check runs here
/// instead of inside the worker so a missing clip answers deterministically;
/// the worker re-stats before opening the device. `STATUS_OK` means
/// "accepted", not "finished".
pub(crate) fn play(backend: &mut Backend, payload: &[u8]) -> CommandOutcome {
    let request: SoundRequest = match sound::parse_play_req(payload) {
        Ok(request) => request,
        Err(_) => return error_reply(),
    };
    // Claim the one-clip guard before any work; a second request while a
    // clip plays is expected, not a fault.
    if backend
        .sound_busy
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        return CommandOutcome::Reply {
            status: VD_STATUS_BUSY,
            payload: Vec::new(),
        };
    }
    if !sound::check_clip(&request.path) {
        // C logs a warning for a non-regular path; no error-cell entry.
        backend.sound_busy.store(false, Ordering::Release);
        return error_reply();
    }
    let busy = Arc::clone(&backend.sound_busy);
    let spawned = std::thread::Builder::new()
        .name("vd-sound".to_string())
        .spawn(move || sound::run_playback(&request, &busy))
        .is_ok();
    if !spawned {
        backend.sound_busy.store(false, Ordering::Release);
        backend.record_error(
            CMD_AUDIO_PLAY,
            &std::io::Error::other("sound worker spawn failed"),
        );
        return error_reply();
    }
    ok_reply()
}
