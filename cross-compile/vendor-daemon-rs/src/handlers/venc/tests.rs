//! VENC handler tests, hardware-free: the `encode_param` mapping/validation
//! is pure, and the dispatch tests use the object table directly. `Vi`,
//! `VencService`, and `VencStream` need `/dev/video*`, `/dev/ion`, and the
//! Hantro core, so `CMD_VENC_REQUEST_STREAM` and the stream-cancel SDK paths
//! are not exercised here (Task 12 hardware probes cover them).

use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use super::*;
use crate::backend::{Backend, BackendObject, VencSpec};
use crate::object::{ObjectKind, VD_OBJ_SLOTS};
use crate::protocol::*;
use crate::push::{PushManager, VideoPushSource};
use crate::ring::Ring;
use crate::server::{CommandContext, CommandHandler, FrameNotifier};
use anyka_sdk::h264::job::H264Profile;
use anyka_sdk::venc::VideoChannel;

static COUNTER: AtomicU32 = AtomicU32::new(0);

/// A fresh `CommandContext` over a temp ring file. The ring file stays on
/// disk (never deleted) so parallel test runs cannot collide.
fn test_context(tag: &str) -> CommandContext {
    let n = COUNTER.fetch_add(1, Ordering::SeqCst);
    let ring_path = PathBuf::from(format!(
        "/tmp/vd-venc-test-{}-{}-{}.shm",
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

/// Split a [`CommandOutcome`] into its reply parts for assertions.
fn reply_of(outcome: CommandOutcome) -> (i32, Vec<u8>) {
    match outcome {
        CommandOutcome::Reply { status, payload } => (status, payload),
        other => panic!("expected a reply, got {other:?}"),
    }
}

const UNKNOWN_TOKEN: u64 = 0xFFFF_FFFF_FFFF_FFFF;

/// Build a 48-byte little-endian `encode_param` payload exactly as C
/// `handle_venc_open` reads it: width, height, then ten `i32`s. The twelve
/// positional arguments mirror the C wire fields one-to-one.
#[allow(clippy::too_many_arguments)]
fn encode_param(
    width: u32,
    height: u32,
    minqp: i32,
    maxqp: i32,
    fps: i32,
    goplen: i32,
    bps: i32,
    profile: i32,
    use_chn: i32,
    enc_grp: i32,
    br_mode: i32,
    enc_out_type: i32,
) -> Vec<u8> {
    let mut payload = Vec::with_capacity(48);
    payload.extend_from_slice(&width.to_le_bytes());
    payload.extend_from_slice(&height.to_le_bytes());
    for value in [
        minqp,
        maxqp,
        fps,
        goplen,
        bps,
        profile,
        use_chn,
        enc_grp,
        br_mode,
        enc_out_type,
    ] {
        payload.extend_from_slice(&value.to_le_bytes());
    }
    payload
}

/// A valid main-channel CBR open payload: 1280x720, QP 20..=40, 15 fps,
/// GOP 30, 2048 kbps, PROFILE_MAIN, enc_grp 1 (main-chn net), H.264.
fn valid_open_payload() -> Vec<u8> {
    encode_param(1280, 720, 20, 40, 15, 30, 2048, 0, 0, 1, 0, 0)
}

/// Open a VENC token through the handler and return it.
fn open_token(backend: &mut Backend, payload: &[u8]) -> u64 {
    let (status, token_payload) = reply_of(super::open(backend, payload));
    assert_eq!(status, STATUS_OK);
    assert_eq!(token_payload.len(), 8);
    u64::from_le_bytes(token_payload.try_into().expect("8-byte token"))
}

/// Read the stored [`VencSpec`] of a live VENC token.
fn stored_spec(backend: &mut Backend, token: u64) -> VencSpec {
    match backend.objects.resolve(token, ObjectKind::Venc) {
        Ok(BackendObject::Venc(spec)) => *spec,
        Ok(_) => panic!("expected a live Venc object"),
        Err(err) => panic!("token resolve failed: {err}"),
    }
}

#[test]
fn test_venc_tokens_are_tracked_and_cleared() {
    let ctx = test_context("venc-tokens");
    let mut backend = Backend::new(ctx.clone());
    let first = open_token(&mut backend, &valid_open_payload());
    let second = open_token(&mut backend, &valid_open_payload());
    assert_eq!(backend.venc_tokens, vec![first, second]);
    // Closing one token removes only its entry.
    let (status, _) = reply_of(super::close(&mut backend, &first.to_le_bytes()));
    assert_eq!(status, STATUS_OK);
    assert_eq!(backend.venc_tokens, vec![second]);
    // VI_CLOSE cleanup drains the stream-owner and VENC-token lists.
    backend.stream_owners.push((u64::MAX, second));
    backend.clear_venc_tokens();
    assert!(backend.venc_tokens.is_empty());
    assert!(backend.stream_owners.is_empty());
    assert!(backend.objects.resolve(second, ObjectKind::Venc).is_err());
}

#[test]
fn test_set_cfg_path_is_ok_noop() {
    let ctx = test_context("cfg");
    let mut backend = Backend::new(ctx.clone());
    // Any payload at all, including an empty one: C logs and answers OK.
    assert_eq!(
        reply_of(super::set_cfg_path(&mut backend, &[])).0,
        STATUS_OK
    );
    assert_eq!(
        reply_of(super::set_cfg_path(&mut backend, b"garbage")).0,
        STATUS_OK
    );
    assert!(backend.last_error.is_none());
}

#[test]
fn test_open_maps_encode_param_to_main_cbr_spec() {
    let ctx = test_context("open-map");
    let mut backend = Backend::new(ctx.clone());
    let token = open_token(&mut backend, &valid_open_payload());
    let spec = stored_spec(&mut backend, token);
    assert_eq!(spec.spec.channel, VideoChannel::Main);
    assert_eq!(spec.spec.video.width, 1280);
    assert_eq!(spec.spec.video.height, 720);
    // The validated Hantro backend only emits Constrained Baseline (6b design
    // deviation); every accepted C profile maps to it.
    assert_eq!(spec.spec.video.profile, H264Profile::ConstrainedBaseline);
    // Wire bps is kbps: 2048 kbps -> 2_048_000 bps.
    assert_eq!(spec.spec.rc.bitrate, 2_048_000);
    assert_eq!(spec.spec.rc.fps_num, 15);
    assert_eq!(spec.spec.rc.fps_den, 1);
    assert_eq!(spec.spec.rc.gop_len, 30);
    assert!(spec.spec.rc.cbr); // br_mode 0 = CBR
    assert!(spec.spec.rc.frame_rc);
    assert_eq!(spec.spec.rc.qp_min, 20);
    assert_eq!(spec.spec.rc.qp_max, 40);
    assert_eq!(spec.spec.rc.width, 1280);
    assert_eq!(spec.spec.rc.height, 720);
    // No hardware is opened at VENC_OPEN.
    assert!(backend.venc_service.is_none());
    assert!(backend.last_error.is_none());
}

#[test]
fn test_open_maps_sub_channel_vbr_spec_and_ignores_enc_grp() {
    let ctx = test_context("open-sub");
    let mut backend = Backend::new(ctx.clone());
    // enc_grp 2 (sub-chn net) is what onvif sends for the sub stream, but the
    // mapping follows use_chn only; enc_grp is accepted and ignored.
    let payload = encode_param(640, 360, 18, 45, 10, 25, 512, 2, 1, 2, 1, 0);
    let token = open_token(&mut backend, &payload);
    let spec = stored_spec(&mut backend, token);
    assert_eq!(spec.spec.channel, VideoChannel::Sub);
    assert_eq!(spec.spec.video.width, 640);
    assert_eq!(spec.spec.video.height, 360);
    assert!(!spec.spec.rc.cbr); // br_mode 1 = VBR
    assert_eq!(spec.spec.rc.bitrate, 512_000);
    assert_eq!(spec.spec.rc.qp_min, 18);
    assert_eq!(spec.spec.rc.qp_max, 45);
}

#[test]
fn test_open_accepts_every_profile_and_max_bitrate_boundary() {
    let ctx = test_context("open-bounds");
    let mut backend = Backend::new(ctx.clone());
    // profile 0..=2 (MAIN/HIGH/BASE) all map to Constrained Baseline.
    for profile in 0..=2 {
        let payload = encode_param(1920, 1080, 0, 51, 30, 60, 1, profile, 0, 0, 0, 0);
        let token = open_token(&mut backend, &payload);
        let spec = stored_spec(&mut backend, token);
        assert_eq!(spec.spec.video.profile, H264Profile::ConstrainedBaseline);
        assert_eq!(spec.spec.rc.qp_min, 0);
        assert_eq!(spec.spec.rc.qp_max, 51);
    }
    // The largest kbps whose bps*1000 still fits a u32 bitrate is accepted;
    // one kbps more overflows and is rejected.
    let payload = encode_param(640, 360, 20, 40, 15, 30, 4_294_967, 0, 0, 0, 0, 0);
    let token = open_token(&mut backend, &payload);
    assert_eq!(
        stored_spec(&mut backend, token).spec.rc.bitrate,
        4_294_967_000
    );
    let payload = encode_param(640, 360, 20, 40, 15, 30, 4_294_968, 0, 0, 0, 0, 0);
    assert_eq!(
        reply_of(super::open(&mut backend, &payload)).0,
        STATUS_ERROR
    );
}

#[test]
fn test_open_rejects_invalid_encode_params() {
    let ctx = test_context("open-bad");
    let mut backend = Backend::new(ctx.clone());
    let cases: Vec<(Vec<u8>, &str)> = vec![
        (valid_open_payload()[..47].to_vec(), "short payload"),
        (
            encode_param(0, 720, 20, 40, 15, 30, 2048, 0, 0, 0, 0, 0),
            "zero width",
        ),
        (
            encode_param(1280, 0, 20, 40, 15, 30, 2048, 0, 0, 0, 0, 0),
            "zero height",
        ),
        (
            encode_param(1280, 720, 20, 40, 0, 30, 2048, 0, 0, 0, 0, 0),
            "zero fps",
        ),
        (
            encode_param(1280, 720, 20, 40, -1, 30, 2048, 0, 0, 0, 0, 0),
            "negative fps",
        ),
        (
            encode_param(1280, 720, 20, 40, 15, 0, 2048, 0, 0, 0, 0, 0),
            "zero goplen",
        ),
        (
            encode_param(1280, 720, 20, 40, 15, -5, 2048, 0, 0, 0, 0, 0),
            "negative goplen",
        ),
        (
            encode_param(1280, 720, 20, 40, 15, 30, 0, 0, 0, 0, 0, 0),
            "zero bps",
        ),
        (
            encode_param(1280, 720, 20, 40, 15, 30, -1, 0, 0, 0, 0, 0),
            "negative bps",
        ),
        (
            encode_param(1280, 720, -1, 40, 15, 30, 2048, 0, 0, 0, 0, 0),
            "negative minqp",
        ),
        (
            encode_param(1280, 720, 20, -1, 15, 30, 2048, 0, 0, 0, 0, 0),
            "negative maxqp",
        ),
        (
            encode_param(1280, 720, 40, 20, 15, 30, 2048, 0, 0, 0, 0, 0),
            "qp range inverted",
        ),
        (
            encode_param(1280, 720, 20, 52, 15, 30, 2048, 0, 0, 0, 0, 0),
            "qp_max above SDK bound",
        ),
        (
            encode_param(1280, 720, 20, 40, 15, 30, 2048, 3, 0, 0, 0, 0),
            "HEVC profile",
        ),
        (
            encode_param(1280, 720, 20, 40, 15, 30, 2048, -1, 0, 0, 0, 0),
            "negative profile",
        ),
        (
            encode_param(1280, 720, 20, 40, 15, 30, 2048, 0, 2, 0, 0, 0),
            "unknown channel",
        ),
        (
            encode_param(1280, 720, 20, 40, 15, 30, 2048, 0, -1, 0, 0, 0),
            "negative channel",
        ),
        (
            encode_param(1280, 720, 20, 40, 15, 30, 2048, 0, 0, 0, 2, 0),
            "unknown br_mode",
        ),
        (
            encode_param(1280, 720, 20, 40, 15, 30, 2048, 0, 0, 0, -1, 0),
            "negative br_mode",
        ),
        (
            encode_param(1280, 720, 20, 40, 15, 30, 2048, 0, 0, 0, 0, 1),
            "MJPEG output",
        ),
        (
            encode_param(1280, 720, 20, 40, 15, 30, 2048, 0, 0, 0, 0, 2),
            "HEVC output",
        ),
    ];
    for (payload, label) in cases {
        assert_eq!(
            reply_of(super::open(&mut backend, &payload)).0,
            STATUS_ERROR,
            "case: {label}"
        );
    }
    // Validation rejections are protocol errors, not hardware failures.
    assert!(backend.last_error.is_none());
}

#[test]
fn test_open_with_full_table_records_error() {
    let ctx = test_context("open-full");
    let mut backend = Backend::new(ctx.clone());
    // Fill every slot with VENC tokens, then one more open must fail and
    // record the registration failure like `vi::open` does.
    for _ in 0..VD_OBJ_SLOTS {
        backend
            .objects
            .register(
                ObjectKind::Venc,
                BackendObject::Venc(VencSpec {
                    spec: encoder_spec_from(&valid_open_payload()).expect("valid"),
                    active_stream: None,
                }),
            )
            .expect("slot free");
    }
    assert_eq!(
        reply_of(super::open(&mut backend, &valid_open_payload())).0,
        STATUS_ERROR
    );
    let last = backend.last_error.as_ref().expect("error recorded");
    assert_eq!(last.number, -1);
    assert!(
        last.message.starts_with("command 11: "),
        "message: {}",
        last.message
    );
}

#[test]
fn test_venc_commands_with_unknown_tokens_return_stale_epoch() {
    let ctx = test_context("stale");
    let mut backend = Backend::new(ctx.clone());
    let unknown = UNKNOWN_TOKEN.to_le_bytes().to_vec();
    assert_eq!(
        reply_of(backend.handle(&ctx, CMD_VENC_CLOSE, &unknown)).0,
        VD_STATUS_STALE_EPOCH
    );
    assert_eq!(
        reply_of(backend.handle(&ctx, CMD_VENC_SET_IFRAME, &unknown)).0,
        VD_STATUS_STALE_EPOCH
    );
    assert_eq!(
        reply_of(backend.handle(&ctx, CMD_VENC_CANCEL_STREAM, &unknown)).0,
        VD_STATUS_STALE_EPOCH
    );
    // SET_RC needs token + bps.
    let mut payload = unknown.clone();
    payload.extend_from_slice(&2048i32.to_le_bytes());
    assert_eq!(
        reply_of(backend.handle(&ctx, CMD_VENC_SET_RC, &payload)).0,
        VD_STATUS_STALE_EPOCH
    );
    // REQUEST_STREAM needs vi + venc tokens; the first unknown one is stale.
    let payload = [unknown.clone(), unknown].concat();
    assert_eq!(
        reply_of(backend.handle(&ctx, CMD_VENC_REQUEST_STREAM, &payload)).0,
        VD_STATUS_STALE_EPOCH
    );
    // Staleness is not recorded.
    assert!(backend.last_error.is_none());
}

#[test]
fn test_token_kind_mismatch_is_stale_epoch() {
    let ctx = test_context("kind");
    let mut backend = Backend::new(ctx.clone());
    let venc_token = open_token(&mut backend, &valid_open_payload());
    // A VENC token where a STREAM token is expected: kind mismatch.
    assert_eq!(
        reply_of(backend.handle(&ctx, CMD_VENC_CANCEL_STREAM, &venc_token.to_le_bytes())).0,
        VD_STATUS_STALE_EPOCH
    );
    // A VENC token in the VI slot of REQUEST_STREAM.
    let payload = [
        venc_token.to_le_bytes().to_vec(),
        venc_token.to_le_bytes().to_vec(),
    ]
    .concat();
    assert_eq!(
        reply_of(backend.handle(&ctx, CMD_VENC_REQUEST_STREAM, &payload)).0,
        VD_STATUS_STALE_EPOCH
    );
}

#[test]
fn test_short_payloads_return_status_error() {
    let ctx = test_context("short");
    let mut backend = Backend::new(ctx.clone());
    assert_eq!(
        reply_of(backend.handle(&ctx, CMD_VENC_CLOSE, &[0u8; 7])).0,
        STATUS_ERROR
    );
    assert_eq!(
        reply_of(backend.handle(&ctx, CMD_VENC_SET_IFRAME, &[0u8; 7])).0,
        STATUS_ERROR
    );
    assert_eq!(
        reply_of(backend.handle(&ctx, CMD_VENC_CANCEL_STREAM, &[0u8; 7])).0,
        STATUS_ERROR
    );
    // SET_RC needs 12 bytes; REQUEST_STREAM needs 16.
    let mut payload = vec![0u8; 11];
    assert_eq!(
        reply_of(backend.handle(&ctx, CMD_VENC_SET_RC, &payload)).0,
        STATUS_ERROR
    );
    payload = vec![0u8; 15];
    assert_eq!(
        reply_of(backend.handle(&ctx, CMD_VENC_REQUEST_STREAM, &payload)).0,
        STATUS_ERROR
    );
    payload = vec![0u8; 47];
    assert_eq!(
        reply_of(backend.handle(&ctx, CMD_VENC_OPEN, &payload)).0,
        STATUS_ERROR
    );
    assert!(backend.last_error.is_none());
}

#[test]
fn test_set_iframe_without_active_stream_is_ok_noop() {
    let ctx = test_context("iframe");
    let mut backend = Backend::new(ctx.clone());
    let token = open_token(&mut backend, &valid_open_payload());
    // No stream requested yet: the command succeeds and records nothing.
    assert_eq!(
        reply_of(backend.handle(&ctx, CMD_VENC_SET_IFRAME, &token.to_le_bytes())).0,
        STATUS_OK
    );
    assert!(backend.last_error.is_none());
}

#[test]
fn test_set_rc_updates_stored_spec_without_hardware() {
    let ctx = test_context("set-rc");
    let mut backend = Backend::new(ctx.clone());
    let token = open_token(&mut backend, &valid_open_payload());
    assert_eq!(stored_spec(&mut backend, token).spec.rc.bitrate, 2_048_000);
    let mut payload = token.to_le_bytes().to_vec();
    payload.extend_from_slice(&3000i32.to_le_bytes());
    assert_eq!(
        reply_of(backend.handle(&ctx, CMD_VENC_SET_RC, &payload)).0,
        STATUS_OK
    );
    // The stored spec carries the new bitrate for the next stream.
    assert_eq!(stored_spec(&mut backend, token).spec.rc.bitrate, 3_000_000);
}

#[test]
fn test_set_rc_rejects_bad_bps_and_keeps_spec() {
    let ctx = test_context("set-rc-bad");
    let mut backend = Backend::new(ctx.clone());
    let token = open_token(&mut backend, &valid_open_payload());
    for bps in [0i32, -1, 4_294_968] {
        let mut payload = token.to_le_bytes().to_vec();
        payload.extend_from_slice(&bps.to_le_bytes());
        assert_eq!(
            reply_of(backend.handle(&ctx, CMD_VENC_SET_RC, &payload)).0,
            STATUS_ERROR,
            "bps {bps}"
        );
    }
    // The stored spec is untouched by every rejection.
    assert_eq!(stored_spec(&mut backend, token).spec.rc.bitrate, 2_048_000);
    assert!(backend.last_error.is_none());
}

#[test]
fn test_close_removes_token_and_second_close_is_stale() {
    let ctx = test_context("close");
    let mut backend = Backend::new(ctx.clone());
    let token = open_token(&mut backend, &valid_open_payload());
    assert_eq!(
        reply_of(backend.handle(&ctx, CMD_VENC_CLOSE, &token.to_le_bytes())).0,
        STATUS_OK
    );
    // The slot is free again: a retry cannot resolve the token.
    assert_eq!(
        reply_of(backend.handle(&ctx, CMD_VENC_CLOSE, &token.to_le_bytes())).0,
        VD_STATUS_STALE_EPOCH
    );
    assert!(backend.last_error.is_none());
}

// ---- Task 7: VENC_START_PUSH / VENC_STOP_PUSH -----------------------------

/// A video source that stays active until stopped: each poll times out after
/// a short wait, so the slot is deterministically Active until stopped.
struct IdleSource;

impl VideoPushSource for IdleSource {
    fn poll_frame(
        &mut self,
        _timeout: Duration,
    ) -> Result<crate::push::VideoFrame, crate::push::SourceError> {
        std::thread::sleep(Duration::from_millis(1));
        Err(crate::push::SourceError::Timeout)
    }
}

/// A source that wedges inside its first poll after signalling `entered`,
/// so a test can wait until the worker is definitely stuck before stopping.
/// (A stop before the first poll is a clean stop, not a wedge: the worker
/// would observe the stop flag and exit without ever polling.)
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
    fn poll_frame(
        &mut self,
        _timeout: Duration,
    ) -> Result<crate::push::VideoFrame, crate::push::SourceError> {
        if let Some(tx) = self.entered_tx.take() {
            let _ = tx.send(());
        }
        // Blocks for the lifetime of the source: a wedged worker.
        let _ = self.receiver.recv();
        Err(crate::push::SourceError::Closed)
    }
}

#[test]
fn test_start_push_policy_runs_before_token_resolve() {
    let ctx = test_context("push-policy");
    let mut backend = Backend::new(ctx.clone());
    // Short payload: the length gate.
    assert_eq!(
        reply_of(backend.handle(&ctx, CMD_VENC_START_PUSH, &[0u8; 11])).0,
        STATUS_ERROR
    );
    // Unsupported stream ids: audio (Task 10) and unknown.
    for stream_id in [STREAM_AUDIO, 3, 99] {
        let mut payload = vec![0u8; 12];
        payload[8..12].copy_from_slice(&stream_id.to_le_bytes());
        assert_eq!(
            reply_of(backend.handle(&ctx, CMD_VENC_START_PUSH, &payload)).0,
            STATUS_ERROR,
            "stream {stream_id}"
        );
    }
    // Unknown stream token on a free slot: stale epoch.
    let mut payload = UNKNOWN_TOKEN.to_le_bytes().to_vec();
    payload.extend_from_slice(&STREAM_MAIN.to_le_bytes());
    assert_eq!(
        reply_of(backend.handle(&ctx, CMD_VENC_START_PUSH, &payload)).0,
        VD_STATUS_STALE_EPOCH
    );
    // An active slot answers idempotent OK even with a garbage token: the
    // slot policy runs before the resolve (C order).
    backend
        .push
        .start_video(STREAM_MAIN, Box::new(IdleSource))
        .expect("start push");
    assert_eq!(
        reply_of(backend.handle(&ctx, CMD_VENC_START_PUSH, &payload)).0,
        STATUS_OK
    );
    assert!(backend.last_error.is_none());
}

#[test]
fn test_start_push_join_pending_is_error_and_stop_reports_it() {
    let ctx = test_context("push-wedge");
    let mut backend = Backend::new(ctx.clone());
    backend.push = PushManager::with_join_timeout(
        ctx.ring.clone(),
        ctx.frames.clone(),
        Duration::from_millis(50),
    );
    let (source, entered_rx) = WedgeSource::new();
    backend
        .push
        .start_video(STREAM_MAIN, Box::new(source))
        .expect("start push");
    entered_rx.recv().expect("worker entered the wedge");
    // A single stop times out: the failure is reported and the slot becomes
    // join-pending (the wedged worker was detached, not joined).
    assert_eq!(
        reply_of(backend.handle(&ctx, CMD_VENC_STOP_PUSH, &STREAM_MAIN.to_le_bytes())).0,
        STATUS_ERROR
    );
    assert_eq!(
        backend.push.slot_status(STREAM_MAIN),
        SlotStatus::JoinPending
    );
    // Start is now refused before the token is ever resolved (C order).
    let mut payload = vec![0u8; 12];
    payload[8..12].copy_from_slice(&STREAM_MAIN.to_le_bytes());
    assert_eq!(
        reply_of(backend.handle(&ctx, CMD_VENC_START_PUSH, &payload)).0,
        STATUS_ERROR
    );
    // Stop-all reports the wedged slot's failure too.
    assert_eq!(
        reply_of(backend.handle(&ctx, CMD_VENC_STOP_PUSH, &[])).0,
        STATUS_ERROR
    );
}

#[test]
fn test_stop_push_single_all_and_unknown_ids() {
    let ctx = test_context("push-stop");
    let mut backend = Backend::new(ctx.clone());
    // Empty payload with nothing running: stop-all succeeds trivially.
    assert_eq!(
        reply_of(backend.handle(&ctx, CMD_VENC_STOP_PUSH, &[])).0,
        STATUS_OK
    );
    // Stop one active slot.
    backend
        .push
        .start_video(STREAM_SUB, Box::new(IdleSource))
        .expect("start push");
    assert_eq!(
        reply_of(backend.handle(&ctx, CMD_VENC_STOP_PUSH, &STREAM_SUB.to_le_bytes())).0,
        STATUS_OK
    );
    assert_eq!(backend.push.slot_status(STREAM_SUB), SlotStatus::Free);
    // The audio slot (2) is a valid index: a no-op stop succeeds (C).
    assert_eq!(
        reply_of(backend.handle(&ctx, CMD_VENC_STOP_PUSH, &STREAM_AUDIO.to_le_bytes())).0,
        STATUS_OK
    );
    // Unknown stream id: protocol error.
    assert_eq!(
        reply_of(backend.handle(&ctx, CMD_VENC_STOP_PUSH, &99u32.to_le_bytes())).0,
        STATUS_ERROR
    );
    assert!(backend.last_error.is_none());
}
