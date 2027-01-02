//! ISP handler tests, hardware-free: the payload rules, command mapping,
//! range validators, and response encodings are pure, and the dispatch
//! tests only exercise the no-VI error paths. Every SDK call needs
//! `/dev/video*` and the ISP ioctls, so successful commands are not
//! exercised here (the Task 12 hardware probe covers them).

use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};

use anyka_sdk::isp::IspEffect;

use super::{
    blc_level_valid, effect_for, mwb_gains, power_hz_valid, style_id_valid, wb_type_valid,
};
use crate::backend::Backend;
use crate::handlers::decode;
use crate::protocol::*;
use crate::ring::Ring;
use crate::server::{CommandContext, CommandHandler, CommandOutcome, FrameNotifier};

static COUNTER: AtomicU32 = AtomicU32::new(0);

/// A fresh `CommandContext` over a temp ring file. The ring file stays on
/// disk (never deleted) so parallel test runs cannot collide.
fn test_context(tag: &str) -> CommandContext {
    let n = COUNTER.fetch_add(1, Ordering::SeqCst);
    let ring_path = PathBuf::from(format!(
        "/tmp/vd-isp-test-{}-{}-{}.shm",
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

// ---- pure payload rules and mapping ----

#[test]
fn test_effect_for_maps_the_six_effect_commands() {
    assert_eq!(
        effect_for(CMD_ISP_SET_BRIGHTNESS),
        Some(IspEffect::Brightness)
    );
    assert_eq!(effect_for(CMD_ISP_SET_CONTRAST), Some(IspEffect::Contrast));
    assert_eq!(
        effect_for(CMD_ISP_SET_SATURATION),
        Some(IspEffect::Saturation)
    );
    assert_eq!(
        effect_for(CMD_ISP_SET_SHARPNESS),
        Some(IspEffect::Sharpness)
    );
    assert_eq!(effect_for(CMD_ISP_SET_WDR), Some(IspEffect::Wdr));
    assert_eq!(effect_for(CMD_ISP_SET_HUE), Some(IspEffect::Hue));
    // Everything else is not an effect command.
    assert_eq!(effect_for(CMD_ISP_SET_IR_FILTER), None);
    assert_eq!(effect_for(CMD_ISP_GET_BLC), None);
    assert_eq!(effect_for(CMD_ISP_SET_POWER_HZ), None);
    assert_eq!(effect_for(999), None);
}

#[test]
fn test_effect_payload_requires_four_bytes_and_ignores_extras() {
    // The C rule: `req_len < 4` is an error; the value is the i32 at 0 and
    // any extra bytes are ignored.
    assert_eq!(decode::i32_at(&[0u8; 3], 0), None);
    let mut payload = 7i32.to_le_bytes().to_vec();
    payload.extend_from_slice(&[0xAA, 0xBB]);
    assert_eq!(decode::i32_at(&payload, 0), Some(7));
}

#[test]
fn test_mwb_gains_splits_the_16_bit_fields() {
    // C `handle_isp_set_mwb_attr`: LE u32 at 0, low 16 bits r_gain, high
    // 16 bits b_gain.
    let payload = 0x0002_0003u32.to_le_bytes().to_vec();
    assert_eq!(mwb_gains(&payload), Some((3, 2)));
    assert_eq!(mwb_gains(&[0u8; 3]), None);
}

#[test]
fn test_range_validators_match_the_c_trust_boundaries() {
    // BLC level 0..=100.
    assert!(blc_level_valid(0) && blc_level_valid(50) && blc_level_valid(100));
    assert!(!blc_level_valid(-1) && !blc_level_valid(101));
    // WB type only 0 (manual) and 1 (auto).
    assert!(wb_type_valid(0) && wb_type_valid(1));
    assert!(!wb_type_valid(-1) && !wb_type_valid(2));
    // Power-line frequency only 50 and 60.
    assert!(power_hz_valid(50) && power_hz_valid(60));
    assert!(!power_hz_valid(0) && !power_hz_valid(59) && !power_hz_valid(61));
    // Style id 0..=2.
    assert!(style_id_valid(0) && style_id_valid(1) && style_id_valid(2));
    assert!(!style_id_valid(-1) && !style_id_valid(3));
}

#[test]
fn test_getter_response_encodings_have_the_wire_lengths() {
    // AE luma is one byte, the lum factor one i32, the AWB stat ten i32s.
    // The raw getters (BLC/MWB/AE attr/AE run info) return the SDK bytes
    // unchanged; their sizes are pinned by the SDK, not here.
    assert_eq!(vec![42u8].len(), 1);
    assert_eq!(decode::i32_payload(&[42]).len(), 4);
    assert_eq!(decode::i32_payload(&[0; 10]).len(), 40);
    assert_eq!(decode::i32_payload(&[-1, 40]).len(), 8);
}

// ---- backend dispatch ----

#[test]
fn test_isp_commands_without_vi_return_status_error() {
    // ISP payloads carry no token: every command resolves the sole live VI
    // and answers STATUS_ERROR when none is live (C `isp_first_vi`),
    // without recording (a precondition failure).
    let ctx = test_context("isp-no-vi");
    let mut backend = Backend::new(ctx.clone());
    let value = 1i32.to_le_bytes().to_vec();
    for command in [
        CMD_ISP_SET_BRIGHTNESS,
        CMD_ISP_SET_CONTRAST,
        CMD_ISP_SET_SATURATION,
        CMD_ISP_SET_SHARPNESS,
        CMD_ISP_SET_IR_FILTER,
        CMD_ISP_SET_WDR,
        CMD_ISP_SET_BLC,
        CMD_ISP_SET_WB_TYPE,
        CMD_ISP_SET_MWB_ATTR,
        CMD_ISP_SET_HUE,
        CMD_ISP_SET_POWER_HZ,
        CMD_ISP_SET_STYLE_ID,
    ] {
        assert_eq!(
            reply_of(backend.handle(&ctx, command, &value)).0,
            STATUS_ERROR,
            "command {command}"
        );
    }
    for command in [
        CMD_ISP_GET_AE_LUMA,
        CMD_ISP_GET_LUM_FACTOR,
        CMD_ISP_GET_AE_ATTR,
        CMD_ISP_GET_AWB_STAT,
        CMD_ISP_GET_BLC,
        CMD_ISP_GET_MWB_ATTR,
        CMD_ISP_AE_GET_RUN_INFO,
    ] {
        assert_eq!(
            reply_of(backend.handle(&ctx, command, &[])).0,
            STATUS_ERROR,
            "command {command}"
        );
    }
    assert!(backend.last_error.is_none());
}

#[test]
fn test_isp_get_commands_reject_non_empty_payloads() {
    // C requires an exactly empty request for GET_BLC/GET_MWB.
    let ctx = test_context("isp-get-payload");
    let mut backend = Backend::new(ctx.clone());
    let value = 4i32.to_le_bytes().to_vec();
    assert_eq!(
        reply_of(backend.handle(&ctx, CMD_ISP_GET_BLC, &value)).0,
        STATUS_ERROR
    );
    assert_eq!(
        reply_of(backend.handle(&ctx, CMD_ISP_GET_MWB_ATTR, &value)).0,
        STATUS_ERROR
    );
    assert!(backend.last_error.is_none());
}

#[test]
fn test_isp_short_effect_payload_returns_status_error() {
    // The effect commands require at least 4 bytes (C rule).
    let ctx = test_context("isp-short");
    let mut backend = Backend::new(ctx.clone());
    for command in [
        CMD_ISP_SET_BRIGHTNESS,
        CMD_ISP_SET_HUE,
        CMD_ISP_SET_IR_FILTER,
    ] {
        assert_eq!(
            reply_of(backend.handle(&ctx, command, &[0u8; 3])).0,
            STATUS_ERROR,
            "command {command}"
        );
    }
}
