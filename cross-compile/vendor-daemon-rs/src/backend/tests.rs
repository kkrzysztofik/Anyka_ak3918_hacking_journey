//! Backend dispatch tests, hardware-free: token staleness, payload length
//! checks, the error cell, and the unimplemented-command path. `Vi` needs
//! `/dev/video*` and `IonPool` needs `/dev/ion`, so every SDK call the
//! tests exercise must fail or be skipped on the host by design.

use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};

use super::*;
use crate::protocol::*;
use crate::push::{SlotStatus, VideoPushSource};
use crate::ring::Ring;
use crate::server::{CommandContext, CommandHandler, FrameNotifier, ServerExit};

static COUNTER: AtomicU32 = AtomicU32::new(0);

/// A fresh `CommandContext` over a temp ring file. The ring file stays on
/// disk (never deleted) so parallel test runs cannot collide.
fn test_context(tag: &str) -> CommandContext {
    let n = COUNTER.fetch_add(1, Ordering::SeqCst);
    let ring_path = PathBuf::from(format!(
        "/tmp/vd-backend-test-{}-{}-{}.shm",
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

#[test]
fn test_backend_new_is_hardware_free_and_fresh_table_is_empty() {
    let ctx = test_context("new");
    let mut backend = Backend::new(ctx.clone());
    assert!(backend.sensor_cfg.is_none());
    assert!(backend.ion_pool.is_none());
    assert!(backend.live_vi.is_none());
    assert!(backend.last_error.is_none());
    // Any token is stale against a fresh table; no hardware was touched.
    let payload = UNKNOWN_TOKEN.to_le_bytes().to_vec();
    assert_eq!(
        reply_of(backend.handle(&ctx, CMD_VI_CLOSE, &payload)).0,
        VD_STATUS_STALE_EPOCH
    );
}

#[test]
fn test_token_commands_with_unknown_token_return_stale_epoch() {
    let ctx = test_context("stale");
    let mut backend = Backend::new(ctx.clone());
    let payload = UNKNOWN_TOKEN.to_le_bytes().to_vec();
    // close / capture on / capture off / sensor resolution: 8-byte token.
    for command in [
        CMD_VI_CLOSE,
        CMD_VI_CAPTURE_ON,
        CMD_VI_CAPTURE_OFF,
        CMD_VI_GET_SENSOR_RESOLUTION,
    ] {
        assert_eq!(
            reply_of(backend.handle(&ctx, command, &payload)).0,
            VD_STATUS_STALE_EPOCH,
            "command {command}"
        );
    }
    // set_channel_attr: u64 token + 12 i32s.
    let mut payload = payload;
    payload.extend_from_slice(&[0u8; 48]);
    assert_eq!(
        reply_of(backend.handle(&ctx, CMD_VI_SET_CHANNEL_ATTR, &payload)).0,
        VD_STATUS_STALE_EPOCH
    );
    // set_flip_mirror: token + 2 flag bytes (extra bytes are ignored).
    payload.extend_from_slice(&[0, 0, 1, 1]);
    assert_eq!(
        reply_of(backend.handle(&ctx, CMD_VI_SET_FLIP_MIRROR, &payload)).0,
        VD_STATUS_STALE_EPOCH
    );
    // Staleness is not a hardware failure: nothing is recorded.
    assert!(backend.last_error.is_none());
}

#[test]
fn test_short_payloads_return_status_error() {
    let ctx = test_context("short");
    let mut backend = Backend::new(ctx.clone());
    // 8-byte token commands with only 7 bytes.
    for command in [
        CMD_VI_CLOSE,
        CMD_VI_CAPTURE_ON,
        CMD_VI_CAPTURE_OFF,
        CMD_VI_GET_SENSOR_RESOLUTION,
    ] {
        assert_eq!(
            reply_of(backend.handle(&ctx, command, &[0u8; 7])).0,
            STATUS_ERROR,
            "command {command}"
        );
    }
    // channel attr needs 56, flip mirror needs 10.
    assert_eq!(
        reply_of(backend.handle(&ctx, CMD_VI_SET_CHANNEL_ATTR, &[0u8; 55])).0,
        STATUS_ERROR
    );
    assert_eq!(
        reply_of(backend.handle(&ctx, CMD_VI_SET_FLIP_MIRROR, &[0u8; 9])).0,
        STATUS_ERROR
    );
    // open needs a 4-byte dev_type.
    assert_eq!(
        reply_of(backend.handle(&ctx, CMD_VI_OPEN, &[0u8; 3])).0,
        STATUS_ERROR
    );
}

#[test]
fn test_open_without_sensor_cfg_is_status_error_and_not_recorded() {
    let ctx = test_context("open-nocfg");
    let mut backend = Backend::new(ctx.clone());
    // A precondition failure (no sensor config yet) is not a hardware error,
    // so the error cell stays empty.
    assert_eq!(
        reply_of(backend.handle(&ctx, CMD_VI_OPEN, &0i32.to_le_bytes())).0,
        STATUS_ERROR
    );
    assert!(backend.last_error.is_none());
    assert!(backend.live_vi.is_none());
    // Non-zero dev_type is rejected the same way.
    assert_eq!(
        reply_of(backend.handle(&ctx, CMD_VI_OPEN, &1i32.to_le_bytes())).0,
        STATUS_ERROR
    );
    assert!(backend.last_error.is_none());
}

#[test]
fn test_match_sensor_failure_records_last_error() {
    let ctx = test_context("match-bad");
    let mut backend = Backend::new(ctx.clone());
    // A path that cannot exist: SensorCfg::load fails cleanly (ConfigIo),
    // the failure is recorded with the daemon-maintained error number.
    assert_eq!(
        reply_of(backend.handle(&ctx, CMD_VI_MATCH_SENSOR, b"/nonexistent/sensor.bin")).0,
        STATUS_ERROR
    );
    let last = backend.last_error.as_ref().expect("error recorded");
    assert_eq!(last.number, -1);
    assert!(
        last.message.starts_with("command 1: "),
        "message: {}",
        last.message
    );
    // The error cell is readable through the protocol commands.
    let (status, payload) = reply_of(backend.handle(&ctx, CMD_GET_ERROR_NO, &[]));
    assert_eq!(status, STATUS_OK);
    assert_eq!(payload, (-1i32).to_le_bytes().to_vec());
    let (status, payload) = reply_of(backend.handle(&ctx, CMD_GET_ERROR_STR, &[]));
    assert_eq!(status, STATUS_OK);
    assert_eq!(*payload.last().expect("nonempty"), 0);
    let message = std::str::from_utf8(&payload[..payload.len() - 1]).expect("utf8");
    assert!(message.starts_with("command 1: "), "message: {message}");
}

#[test]
fn test_get_error_commands_with_no_error_yet() {
    let ctx = test_context("error-empty");
    let mut backend = Backend::new(ctx.clone());
    // No error yet: number 0 and C's literal `(null)` string.
    let (status, payload) = reply_of(backend.handle(&ctx, CMD_GET_ERROR_NO, &[]));
    assert_eq!(status, STATUS_OK);
    assert_eq!(payload, 0i32.to_le_bytes().to_vec());
    let (status, payload) = reply_of(backend.handle(&ctx, CMD_GET_ERROR_STR, &[]));
    assert_eq!(status, STATUS_OK);
    assert_eq!(payload, b"(null)\0".to_vec());
}

#[test]
fn test_short_payloads_are_rejected_without_recording() {
    let ctx = test_context("short-payload");
    let mut backend = Backend::new(ctx.clone());
    // VENC_SET_CFG_PATH is the C no-op: STATUS_OK, no hardware, no payload.
    let (status, payload) = reply_of(backend.handle(&ctx, CMD_VENC_SET_CFG_PATH, &[]));
    assert_eq!(status, STATUS_OK);
    assert!(payload.is_empty());
    // Every implemented command validates its payload length first, so an
    // empty payload is a protocol rejection: STATUS_ERROR, and the error
    // cell stays untouched because only failed SDK calls are recorded.
    for command in [
        CMD_OSD_INIT,
        CMD_ISP_SET_BRIGHTNESS,
        CMD_AI_OPEN,
        CMD_AENC_OPEN,
        CMD_AUDIO_START_PUSH,
        CMD_AUDIO_PLAY,
    ] {
        assert_eq!(
            reply_of(backend.handle(&ctx, command, &[])).0,
            STATUS_ERROR,
            "command {command}"
        );
    }
    assert!(backend.last_error.is_none());
}

// ---- Task 7: on_exit tears the push workers down --------------------------

/// A video source that ends immediately: the worker exits cleanly on its
/// first poll. The slot still counts as active until `on_exit` stops it,
/// which is all the clean-shutdown path needs to exercise.
struct ImmediatelyClosedSource;

impl VideoPushSource for ImmediatelyClosedSource {
    fn poll_frame(
        &mut self,
        _timeout: std::time::Duration,
    ) -> Result<crate::push::VideoFrame, crate::push::SourceError> {
        Err(crate::push::SourceError::Closed)
    }
}

#[test]
fn test_on_exit_clean_shutdown_stops_push_workers() {
    let ctx = test_context("on-exit-push");
    let mut backend = Backend::new(ctx.clone());
    backend
        .push
        .start_video(STREAM_MAIN, Box::new(ImmediatelyClosedSource))
        .expect("start push");
    assert_eq!(backend.push.slot_status(STREAM_MAIN), SlotStatus::Active);
    backend.on_exit(&ctx, ServerExit::CleanShutdown);
    // Every worker joined and no slot is left join-pending.
    assert!(!backend.push.any_join_pending());
    assert_eq!(backend.push.slot_status(STREAM_MAIN), SlotStatus::Free);
}
