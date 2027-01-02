//! VENC (video encoder) command handlers.
//!
//! Each handler follows the C daemon's order of operations: payload length
//! checks first, then object-table resolution (`VD_STATUS_STALE_EPOCH` on a
//! stale token), then the SDK call. `CMD_VENC_OPEN` is hardware-free: it
//! validates the 48-byte `encode_param` wire layout and stores a
//! [`VencSpec`] token; the encoder hardware opens lazily on the first
//! `CMD_VENC_REQUEST_STREAM`, which starts the shared [`VencService`] or
//! attaches another encoder to the live one.
//!
//! Deliberate 6b deviations from C (design doc, "Deliberate deviations"):
//! `PROFILE_MAIN`/`HIGH`/`BASE` all map to the Hantro backend's supported
//! Constrained Baseline, MJPEG/HEVC outputs are rejected, and the C open
//! workarounds (scene check, I-size method, GOP readback) have no Hantro
//! equivalent — the requested GOP goes through the encoder/RC spec instead.

#[cfg(test)]
mod tests;

use std::sync::Arc;

use anyka_sdk::h264::job::{EncoderConfig, H264Profile};
use anyka_sdk::h264::rc::RcConfig;
use anyka_sdk::venc::{EncoderSpec, VencError, VencService, VideoChannel};

use crate::backend::{Backend, BackendObject, VencSpec};
use crate::handlers::decode;
use crate::object::ObjectKind;
use crate::protocol::{
    CMD_VENC_CANCEL_STREAM, CMD_VENC_CLOSE, CMD_VENC_OPEN, CMD_VENC_REQUEST_STREAM,
    CMD_VENC_SET_IFRAME, CMD_VENC_SET_RC, CMD_VENC_START_PUSH, STATUS_ERROR, STATUS_OK,
    STREAM_MAIN, STREAM_SUB, VD_STATUS_STALE_EPOCH,
};
use crate::push::{SlotStatus, StartError, VencStreamSource, slot_index};
use crate::server::CommandOutcome;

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

/// A `STATUS_OK` reply with no payload.
fn ok_reply() -> CommandOutcome {
    CommandOutcome::Reply {
        status: STATUS_OK,
        payload: Vec::new(),
    }
}

/// H.264 output type (C `H264_ENC_TYPE`); MJPEG/HEVC are rejected in 6b.
const ENC_OUT_TYPE_H264: i32 = 0;
/// Largest H.264 QP the SDK rate control accepts (`RC_QP_MAX`).
const RC_QP_MAX: i32 = 51;

/// Map a 48-byte `encode_param` payload to an [`EncoderSpec`].
///
/// The wire layout is C `struct encode_param`, all little-endian: width,
/// height, then `minqp, maxqp, fps, goplen, bps, profile, use_chn, enc_grp,
/// br_mode, enc_out_type` as `i32`s. The wire `bps` is kbps (onvif-rust
/// sends the configured kbps), so the rate-control bitrate is `bps * 1000`
/// and must fit a `u32`. `enc_grp` is accepted but ignored: the Hantro path
/// has one encoder group per channel and onvif sends 1 (main) / 2 (sub).
/// Returns `None` for a short payload or any invalid value; the handler maps
/// that to `STATUS_ERROR` without recording (a protocol rejection, not a
/// hardware failure).
pub(crate) fn encoder_spec_from(payload: &[u8]) -> Option<EncoderSpec> {
    if payload.len() < 48 {
        return None;
    }
    let width = decode::u32_at(payload, 0)?;
    let height = decode::u32_at(payload, 4)?;
    let minqp = decode::i32_at(payload, 8)?;
    let maxqp = decode::i32_at(payload, 12)?;
    let fps = decode::i32_at(payload, 16)?;
    let goplen = decode::i32_at(payload, 20)?;
    let bps = decode::i32_at(payload, 24)?;
    let profile = decode::i32_at(payload, 28)?;
    let use_chn = decode::i32_at(payload, 32)?;
    // enc_grp (offset 36) is read for wire parity but ignored.
    let _enc_grp = decode::i32_at(payload, 36)?;
    let br_mode = decode::i32_at(payload, 40)?;
    let enc_out_type = decode::i32_at(payload, 44)?;

    if width == 0 || height == 0 || fps <= 0 || goplen <= 0 || bps <= 0 {
        return None;
    }
    // kbps -> bps, checked: the SDK bitrate is a u32.
    let bitrate = u32::try_from(i64::from(bps) * 1000).ok()?;
    // C profiles MAIN/HIGH/BASE; the HEVC profiles are rejected with the
    // HEVC output type. Every accepted profile maps to Constrained Baseline.
    if !(0..=2).contains(&profile) {
        return None;
    }
    let channel = match use_chn {
        0 => VideoChannel::Main,
        1 => VideoChannel::Sub,
        _ => return None,
    };
    // CBR (0) / VBR (1) only.
    if !(0..=1).contains(&br_mode) {
        return None;
    }
    if enc_out_type != ENC_OUT_TYPE_H264 {
        return None;
    }
    // A usable QP range: non-negative, ordered, and within the SDK bound.
    if minqp < 0 || maxqp < 0 || minqp > maxqp || maxqp > RC_QP_MAX {
        return None;
    }

    Some(EncoderSpec {
        channel,
        video: EncoderConfig {
            width,
            height,
            profile: H264Profile::ConstrainedBaseline,
            ..EncoderConfig::default()
        },
        rc: RcConfig {
            width,
            height,
            bitrate,
            fps_num: fps as u32,
            fps_den: 1,
            gop_len: goplen as u32,
            cbr: br_mode == 0,
            frame_rc: true,
            qp_min: minqp as u32,
            qp_max: maxqp as u32,
            ..RcConfig::default()
        },
    })
}

/// Validate a `CMD_VENC_SET_RC` bitrate (wire kbps) into a checked bps value.
fn set_rc_bitrate(bps: i32) -> Option<u32> {
    if bps <= 0 {
        return None;
    }
    u32::try_from(i64::from(bps) * 1000).ok()
}

/// `CMD_VENC_SET_CFG_PATH`: a no-op that answers `STATUS_OK`, as C does
/// (the libre_anyka_app SDK needs no configuration path).
pub(crate) fn set_cfg_path(_backend: &mut Backend, _payload: &[u8]) -> CommandOutcome {
    ok_reply()
}

/// `CMD_VENC_OPEN`: validate `encode_param` and register a `VencSpec` token.
///
/// No hardware is opened here; the first `CMD_VENC_REQUEST_STREAM` starts the
/// encoder. A full object table is recorded like `vi::open` records it.
pub(crate) fn open(backend: &mut Backend, payload: &[u8]) -> CommandOutcome {
    let Some(spec) = encoder_spec_from(payload) else {
        return error_reply();
    };
    match backend.objects.register(
        ObjectKind::Venc,
        BackendObject::Venc(VencSpec {
            spec,
            active_stream: None,
        }),
    ) {
        Ok(token) => {
            backend.venc_tokens.push(token);
            CommandOutcome::Reply {
                status: STATUS_OK,
                payload: decode::token_payload(token),
            }
        }
        Err(err) => {
            backend.record_error(CMD_VENC_OPEN, &err);
            error_reply()
        }
    }
}

/// `CMD_VENC_CLOSE`: remove the VENC token, cancelling its active stream
/// first (the same cleanup path as `CMD_VENC_CANCEL_STREAM`).
///
/// If the stream cancel fails, the VENC token stays live so a retry can
/// find the half-torn-down encoder, matching C's failure handling.
pub(crate) fn close(backend: &mut Backend, payload: &[u8]) -> CommandOutcome {
    let Some(token) = decode::u64_at(payload, 0) else {
        return error_reply();
    };
    // C order: length -> resolve -> cancel the active stream -> unregister.
    // Resolve first so an unknown token gets VD_STATUS_STALE_EPOCH.
    let active_stream = {
        let Ok(BackendObject::Venc(venc)) = backend.objects.resolve(token, ObjectKind::Venc) else {
            return stale_reply();
        };
        venc.active_stream
    };
    let cancel = match active_stream {
        Some(stream_token) => cancel_registered_stream(backend, stream_token, CMD_VENC_CLOSE),
        None => ok_reply(),
    };
    if !matches!(
        cancel,
        CommandOutcome::Reply {
            status: STATUS_OK,
            ..
        }
    ) {
        // Stream cleanup failed: keep the VENC token tracked for reclaim,
        // exactly as C keeps the object when `ak_venc_close` fails.
        return cancel;
    }
    // The table guarantees the stored kind, so the only `Some` case is the
    // live token just resolved; retire it now that its stream is gone.
    match backend.objects.unregister(token, ObjectKind::Venc) {
        Some(BackendObject::Venc(_)) => {
            backend.venc_tokens.retain(|candidate| *candidate != token);
            ok_reply()
        }
        _ => stale_reply(),
    }
}

/// Cancel one already-live STREAM token: stop its push worker, retire the
/// token, remove the encoder, stop and drop the service when no encoders
/// remain, and clear the owning VENC token's active link.
///
/// `command` names the entry command for the last-error cell. Called by
/// `CMD_VENC_CANCEL_STREAM`, `CMD_VENC_CLOSE`, and a repeated
/// `CMD_VENC_REQUEST_STREAM`.
fn cancel_registered_stream(
    backend: &mut Backend,
    stream_token: u64,
    command: i32,
) -> CommandOutcome {
    let (encoder_id, channel) = {
        let Ok(BackendObject::Stream(stream)) =
            backend.objects.resolve(stream_token, ObjectKind::Stream)
        else {
            // Already gone: nothing left to do.
            return ok_reply();
        };
        (stream.id(), stream.channel())
    };
    // A worker watching this stream exits on StreamClosed by itself, but the
    // slot would still report Active. Stop and join it before retiring the
    // encoder so a subsequent start actually spawns a worker.
    let stream_id = match channel {
        VideoChannel::Main => STREAM_MAIN,
        VideoChannel::Sub => STREAM_SUB,
    };
    if let Err(err) = backend.push.stop_slot(stream_id) {
        backend.record_error(command, &err);
        return error_reply();
    }
    // Retire the token before the SDK removal runs: a client retry must not
    // resolve the stream again in the meantime (C does the same).
    let Some(BackendObject::Stream(_stream)) =
        backend.objects.unregister(stream_token, ObjectKind::Stream)
    else {
        return ok_reply();
    };
    // The unregistered Arc drops here; the encoder index came from the
    // resolve above.
    // The owner lookup answers which VENC token's active link to clear; the
    // entry is removed whether or not the owner is still live.
    let venc_token = match backend
        .stream_owners
        .iter()
        .position(|(token, _)| *token == stream_token)
    {
        Some(index) => Some(backend.stream_owners.remove(index).1),
        None => None,
    };
    let mut remove_failed = false;
    if let Some(service) = backend.venc_service.as_mut()
        && let Err(err) = service.remove_encoder(encoder_id)
    {
        backend.record_error(command, &err);
        remove_failed = true;
    }
    if backend.stream_owners.is_empty() {
        // No encoders remain: stop and drop the service (Drop stops the
        // workers and releases their frames).
        backend.venc_service = None;
    }
    if let Some(venc_token) = venc_token
        && let Ok(BackendObject::Venc(venc)) = backend.objects.resolve(venc_token, ObjectKind::Venc)
    {
        venc.active_stream = None;
    }
    if remove_failed {
        error_reply()
    } else {
        ok_reply()
    }
}

/// `CMD_VENC_SET_RC`: update the stored spec's bitrate and, when a stream is
/// active, reconfigure it.
///
/// The stored spec is written only after a successful reconfigure, so a
/// failed reconfigure leaves it unchanged (the next stream starts with the
/// old rate control).
pub(crate) fn set_rc(backend: &mut Backend, payload: &[u8]) -> CommandOutcome {
    // C checks the full 12-byte frame length before touching any token.
    if payload.len() < 12 {
        return error_reply();
    }
    let Some(token) = decode::u64_at(payload, 0) else {
        return error_reply();
    };
    // C order: length -> token resolve -> decode -> SDK.
    let (mut updated, active_stream) = {
        let Ok(BackendObject::Venc(venc)) = backend.objects.resolve(token, ObjectKind::Venc) else {
            return stale_reply();
        };
        (venc.spec, venc.active_stream)
    };
    let Some(bps) = decode::i32_at(payload, 8) else {
        return error_reply();
    };
    let Some(bitrate) = set_rc_bitrate(bps) else {
        return error_reply();
    };
    updated.rc.bitrate = bitrate;
    if let Some(stream_token) = active_stream {
        let reconfigure = {
            let Ok(BackendObject::Stream(stream)) =
                backend.objects.resolve(stream_token, ObjectKind::Stream)
            else {
                return error_reply();
            };
            stream.reconfigure(updated.rc)
        };
        if let Err(err) = reconfigure {
            backend.record_error(CMD_VENC_SET_RC, &err);
            return error_reply();
        }
    }
    if let Ok(BackendObject::Venc(venc)) = backend.objects.resolve(token, ObjectKind::Venc) {
        venc.spec = updated;
    }
    ok_reply()
}

/// `CMD_VENC_SET_IFRAME`: request an IDR on the active stream.
///
/// With no active stream this is a successful no-op; the C daemon's encoder
/// accepts the request against its open handle, and there is nothing to
/// request here, so the command answers `STATUS_OK` like C's success path.
pub(crate) fn set_iframe(backend: &mut Backend, payload: &[u8]) -> CommandOutcome {
    let Some(token) = decode::u64_at(payload, 0) else {
        return error_reply();
    };
    let active_stream = {
        let Ok(BackendObject::Venc(venc)) = backend.objects.resolve(token, ObjectKind::Venc) else {
            return stale_reply();
        };
        venc.active_stream
    };
    let Some(stream_token) = active_stream else {
        return ok_reply();
    };
    let result = {
        let Ok(BackendObject::Stream(stream)) =
            backend.objects.resolve(stream_token, ObjectKind::Stream)
        else {
            return error_reply();
        };
        stream.request_intra()
    };
    match result {
        Ok(()) => ok_reply(),
        Err(err) => {
            backend.record_error(CMD_VENC_SET_IFRAME, &err);
            error_reply()
        }
    }
}

/// `CMD_VENC_REQUEST_STREAM`: open the encoder hardware for a `VencSpec`.
///
/// Resolves the VI and VENC tokens (either one stale is `VD_STATUS_STALE_EPOCH`),
/// requires the backend IonPool, then starts [`VencService::start_shared`]
/// with the spec when no service exists or calls [`VencService::add_encoder`]
/// on the live one. The returned handle is wrapped in an `Arc`, registered as
/// a STREAM token, and linked from the VENC token. If registration fails
/// after the stream was created, the encoder is removed again and the
/// service dropped when it holds no encoders.
pub(crate) fn request_stream(backend: &mut Backend, payload: &[u8]) -> CommandOutcome {
    // C checks the full 16-byte frame length before touching any token.
    if payload.len() < 16 {
        return error_reply();
    }
    let Some(vi_token) = decode::u64_at(payload, 0) else {
        return error_reply();
    };
    let Some(venc_token) = decode::u64_at(payload, 8) else {
        return error_reply();
    };
    // C resolves both tokens before touching hardware; either failure is
    // VD_STATUS_STALE_EPOCH (kind mismatches included).
    let vi = {
        let Ok(BackendObject::Vi(vi)) = backend.objects.resolve(vi_token, ObjectKind::Vi) else {
            return stale_reply();
        };
        vi.clone()
    };
    let (spec, stale_active_stream) = {
        let Ok(BackendObject::Venc(venc)) = backend.objects.resolve(venc_token, ObjectKind::Venc)
        else {
            return stale_reply();
        };
        (venc.spec, venc.active_stream)
    };
    let Some(pool) = backend.ion_pool.clone() else {
        // VI_OPEN creates the pool, so a VI token without one is inconsistent
        // state rather than an SDK failure: no error recorded.
        return error_reply();
    };
    // A repeat request replaces any live stream on this VENC token: retire it
    // through the shared cancel path so nothing is orphaned.
    if let Some(stream_token) = stale_active_stream {
        let outcome = cancel_registered_stream(backend, stream_token, CMD_VENC_REQUEST_STREAM);
        if !matches!(
            outcome,
            CommandOutcome::Reply {
                status: STATUS_OK,
                ..
            }
        ) {
            return outcome;
        }
    }
    // Start the fresh service or attach to the live one. The new service
    // handle is kept aside here and stored after the match so no borrow of
    // `backend.venc_service` is live across the assignment below.
    let mut pending_service: Option<VencService> = None;
    let stream_result = match backend.venc_service.as_mut() {
        Some(service) => service.add_encoder(spec),
        None => match VencService::start_shared(vi, pool, vec![spec]) {
            Ok((service, mut streams)) => {
                pending_service = Some(service);
                streams.pop().ok_or_else(|| {
                    VencError::WorkerFailed("start_shared returned no stream handle".into())
                })
            }
            Err(err) => Err(err),
        },
    };
    let stream = match stream_result {
        Ok(stream) => stream,
        Err(err) => {
            backend.record_error(CMD_VENC_REQUEST_STREAM, &err);
            return error_reply();
        }
    };
    if let Some(service) = pending_service {
        backend.venc_service = Some(service);
    }
    let stream = Arc::new(stream);
    let stream_token = match backend.objects.register(
        ObjectKind::Stream,
        BackendObject::Stream(Arc::clone(&stream)),
    ) {
        Ok(token) => token,
        Err(err) => {
            backend.record_error(CMD_VENC_REQUEST_STREAM, &err);
            // Registration failed after the stream was created: remove the
            // encoder again, and drop the service when it holds no encoders.
            if let Some(service) = backend.venc_service.as_mut() {
                let _ = service.remove_encoder(stream.id());
            }
            if backend.stream_owners.is_empty() {
                backend.venc_service = None;
            }
            return error_reply();
        }
    };
    // Link the stream into both directions: the VENC token's active-stream
    // field and the reverse owner map used by the cancel path.
    if let Ok(BackendObject::Venc(venc)) = backend.objects.resolve(venc_token, ObjectKind::Venc) {
        venc.active_stream = Some(stream_token);
    }
    backend.stream_owners.push((stream_token, venc_token));
    CommandOutcome::Reply {
        status: STATUS_OK,
        payload: decode::token_payload(stream_token),
    }
}

/// `CMD_VENC_CANCEL_STREAM`: retire a STREAM token and remove its encoder.
pub(crate) fn cancel_stream(backend: &mut Backend, payload: &[u8]) -> CommandOutcome {
    let Some(token) = decode::u64_at(payload, 0) else {
        return error_reply();
    };
    // Resolve first so an unknown or wrong-kind token gets
    // VD_STATUS_STALE_EPOCH exactly as C's vd_obj_resolve does.
    match backend.objects.resolve(token, ObjectKind::Stream) {
        Ok(_) => cancel_registered_stream(backend, token, CMD_VENC_CANCEL_STREAM),
        Err(_) => stale_reply(),
    }
}

/// `CMD_VENC_START_PUSH`: start push delivery for one video stream.
///
/// Wire format: `[u64 stream_handle][u32 stream_id]` = 12 bytes. C order:
/// length, then the slot policy (join-pending refuses, an active slot is an
/// idempotent OK), then the token resolve. The policy runs before the
/// resolve so a client retry against an active slot succeeds even if it lost
/// the token.
pub(crate) fn start_push(backend: &mut Backend, payload: &[u8]) -> CommandOutcome {
    if payload.len() < 12 {
        return error_reply();
    }
    let Some(stream_id) = decode::u32_at(payload, 8) else {
        return error_reply();
    };
    // Audio push rides its own CMD_AUDIO_START_PUSH; this command covers
    // the two video streams only.
    if !matches!(stream_id, STREAM_MAIN | STREAM_SUB) {
        return error_reply();
    }
    match backend.push.slot_status(stream_id) {
        SlotStatus::JoinPending => return error_reply(),
        SlotStatus::Active => return ok_reply(),
        SlotStatus::Free => {}
    }
    let Some(token) = decode::u64_at(payload, 0) else {
        return error_reply();
    };
    let stream = match backend.objects.resolve(token, ObjectKind::Stream) {
        Ok(BackendObject::Stream(stream)) => stream,
        // Unknown, stale, or wrong-kind: C answers VD_STATUS_STALE_EPOCH.
        _ => return stale_reply(),
    };
    match backend.push.start_video(
        stream_id,
        Box::new(VencStreamSource::new(Arc::clone(stream))),
    ) {
        Ok(()) => ok_reply(),
        // The slot policy above already covers these; they stay unreachable
        // without a concurrent stop between the policy check and the start.
        Err(StartError::InvalidSlot) | Err(StartError::JoinPending) => error_reply(),
        Err(StartError::Spawn(err)) => {
            backend.record_error(CMD_VENC_START_PUSH, &err);
            error_reply()
        }
    }
}

/// `CMD_VENC_STOP_PUSH`: stop push delivery for one stream (`[u32
/// stream_id]`), or every stream when the payload is empty. C semantics:
/// an unknown stream id is a protocol error; a single stop that cannot join
/// its worker fails the reply; stop-all fails if any slot fails.
pub(crate) fn stop_push(backend: &mut Backend, payload: &[u8]) -> CommandOutcome {
    if payload.len() >= 4 {
        let Some(stream_id) = decode::u32_at(payload, 0) else {
            return error_reply();
        };
        // C: an unsupported stream_id is STATUS_ERROR, not a silent no-op.
        if slot_index(stream_id).is_none() {
            return error_reply();
        }
        match backend.push.stop_slot(stream_id) {
            Ok(()) => ok_reply(),
            Err(_) => error_reply(),
        }
    } else {
        // Stop-all covers the audio slot too; the audio worker tears its
        // chain down after the join.
        match backend.push.stop_all() {
            Ok(()) => ok_reply(),
            Err(_) => error_reply(),
        }
    }
}
