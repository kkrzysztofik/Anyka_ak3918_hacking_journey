//! OSD handler tests, hardware-free: the payload decoders and range checks
//! are pure, and the dispatch tests only exercise the no-session and
//! bad-token error paths. Font loading and `Osd` need the font file and the
//! ISP hardware, so a successful OSD session is not exercised here (the
//! Task 12 hardware probe covers it).

use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};

use anyka_sdk::osd::{OsdChannel, OsdStyle};

use super::{channel_of, draw_str_args, enable_args, set_rect_args, style_args};
use crate::backend::Backend;
use crate::protocol::*;
use crate::ring::Ring;
use crate::server::{CommandContext, CommandHandler, CommandOutcome, FrameNotifier};

static COUNTER: AtomicU32 = AtomicU32::new(0);

/// A fresh `CommandContext` over a temp ring file. The ring file stays on
/// disk (never deleted) so parallel test runs cannot collide.
fn test_context(tag: &str) -> CommandContext {
    let n = COUNTER.fetch_add(1, Ordering::SeqCst);
    let ring_path = PathBuf::from(format!(
        "/tmp/vd-osd-test-{}-{}-{}.shm",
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

/// Build a payload from little-endian `i32`s.
fn i32_payload(values: &[i32]) -> Vec<u8> {
    let mut payload = Vec::new();
    for value in values {
        payload.extend_from_slice(&value.to_le_bytes());
    }
    payload
}

// ---- pure argument decoding ----

#[test]
fn test_set_rect_args_accepts_valid_payload() {
    // token + channel 0, rect 1, signed x/y, w/h.
    let mut payload = UNKNOWN_TOKEN.to_le_bytes().to_vec();
    payload.extend_from_slice(&i32_payload(&[0, 1, -10, 20, 100, 50]));
    let (token, args) = set_rect_args(&payload).expect("valid set_rect payload");
    assert_eq!(token, UNKNOWN_TOKEN);
    assert_eq!(args.channel, OsdChannel::Main);
    assert_eq!(
        (args.x, args.y, args.width, args.height),
        (-10, 20, 100, 50)
    );
    // The sub channel maps to the SDK sub canvas.
    let mut payload = UNKNOWN_TOKEN.to_le_bytes().to_vec();
    payload.extend_from_slice(&i32_payload(&[1, 2, 0, 0, 64, 32]));
    let (_, args) = set_rect_args(&payload).expect("valid sub set_rect payload");
    assert_eq!(args.channel, OsdChannel::Sub);
}

#[test]
fn test_set_rect_args_rejects_short_payload() {
    assert!(set_rect_args(&[0u8; 31]).is_none());
}

#[test]
fn test_set_rect_args_rejects_bad_channel_and_rect() {
    for (channel, rect) in [(2, 0), (-1, 0), (0, 3), (0, -1)] {
        let mut payload = UNKNOWN_TOKEN.to_le_bytes().to_vec();
        payload.extend_from_slice(&i32_payload(&[channel, rect, 0, 0, 1, 1]));
        assert_eq!(
            set_rect_args(&payload),
            None,
            "channel {channel} rect {rect}"
        );
    }
}

#[test]
fn test_set_rect_args_rejects_negative_dimensions() {
    let mut payload = UNKNOWN_TOKEN.to_le_bytes().to_vec();
    payload.extend_from_slice(&i32_payload(&[0, 0, 0, 0, -1, 1]));
    assert_eq!(set_rect_args(&payload), None);
    let mut payload = UNKNOWN_TOKEN.to_le_bytes().to_vec();
    payload.extend_from_slice(&i32_payload(&[0, 0, 0, 0, 1, -1]));
    assert_eq!(set_rect_args(&payload), None);
}

#[test]
fn test_channel_of_maps_only_main_and_sub() {
    assert_eq!(channel_of(0), Some(OsdChannel::Main));
    assert_eq!(channel_of(1), Some(OsdChannel::Sub));
    assert_eq!(channel_of(2), None);
    assert_eq!(channel_of(-1), None);
}

#[test]
fn test_draw_str_args_decodes_glyphs_little_endian() {
    // channel 1, rect 2, x 3, y -4, count 2, two LE glyphs, one extra byte.
    let mut payload = i32_payload(&[1, 2, 3, -4]);
    payload.extend_from_slice(&2u16.to_le_bytes());
    payload.extend_from_slice(&0x0201u16.to_le_bytes());
    payload.extend_from_slice(&0x0403u16.to_le_bytes());
    payload.push(0xFF); // extra bytes are ignored
    let args = draw_str_args(&payload).expect("valid draw_str payload");
    assert_eq!(args.channel, OsdChannel::Sub);
    assert_eq!((args.x, args.y), (3, -4));
    assert_eq!(args.glyphs, vec![0x0201, 0x0403]);
}

#[test]
fn test_draw_str_args_rejects_short_payload() {
    assert!(draw_str_args(&[0u8; 17]).is_none());
}

#[test]
fn test_draw_str_args_rejects_bad_counts_and_lengths() {
    // count 0.
    let mut payload = i32_payload(&[0, 0, 0, 0]);
    payload.extend_from_slice(&0u16.to_le_bytes());
    assert_eq!(draw_str_args(&payload), None);
    // count above the 128-glyph bound.
    let mut payload = i32_payload(&[0, 0, 0, 0]);
    payload.extend_from_slice(&129u16.to_le_bytes());
    payload.extend_from_slice(&vec![0u8; 258]);
    assert_eq!(draw_str_args(&payload), None);
    // count 2 but only one glyph fully present.
    let mut payload = i32_payload(&[0, 0, 0, 0]);
    payload.extend_from_slice(&2u16.to_le_bytes());
    payload.extend_from_slice(&0x0102u16.to_le_bytes());
    assert_eq!(draw_str_args(&payload), None);
    // count 1 with exactly 18 bytes is valid.
    let mut payload = i32_payload(&[0, 0, 0, 0]);
    payload.extend_from_slice(&1u16.to_le_bytes());
    payload.extend_from_slice(&0x0041u16.to_le_bytes());
    assert!(draw_str_args(&payload).is_some());
}

#[test]
fn test_draw_str_args_rejects_bad_channel_and_rect() {
    for (channel, rect) in [(2, 0), (-1, 0), (0, 3), (0, -1)] {
        let mut payload = i32_payload(&[channel, rect, 0, 0]);
        payload.extend_from_slice(&1u16.to_le_bytes());
        payload.extend_from_slice(&0x0041u16.to_le_bytes());
        assert_eq!(
            draw_str_args(&payload),
            None,
            "channel {channel} rect {rect}"
        );
    }
}

#[test]
fn test_enable_args_accepts_valid_payload() {
    let payload = i32_payload(&[0, 1, 7]);
    assert_eq!(enable_args(&payload), Some((OsdChannel::Main, 7)));
    let payload = i32_payload(&[1, 2, 0]);
    assert_eq!(enable_args(&payload), Some((OsdChannel::Sub, 0)));
}

#[test]
fn test_enable_args_rejects_short_and_bad_args() {
    assert_eq!(enable_args(&i32_payload(&[0, 0])), None);
    assert_eq!(enable_args(&i32_payload(&[2, 0, 0])), None);
    assert_eq!(enable_args(&i32_payload(&[0, -1, 0])), None);
}

#[test]
fn test_style_args_accepts_valid_payload() {
    let payload = i32_payload(&[1, 2, 3, 100]);
    assert_eq!(
        style_args(&payload),
        Some(OsdStyle {
            foreground: 1,
            background: 2,
            edge: 3,
            alpha: 100,
        })
    );
    let payload = i32_payload(&[0, 0, 0, 1]);
    assert!(style_args(&payload).is_some());
}

#[test]
fn test_style_args_rejects_short_and_out_of_range() {
    assert_eq!(style_args(&i32_payload(&[0, 0, 0])), None);
    for values in [
        [16, 0, 0, 50],
        [-1, 0, 0, 50],
        [0, 16, 0, 50],
        [0, 0, 16, 50],
        [0, 0, 0, 0],
        [0, 0, 0, 101],
        [0, 0, 0, -1],
    ] {
        assert_eq!(style_args(&i32_payload(&values)), None, "{values:?}");
    }
}

// ---- backend dispatch ----

#[test]
fn test_osd_bad_token_is_status_error_not_stale_epoch() {
    // Unlike the VI commands, OSD_INIT and OSD_SET_RECT answer STATUS_ERROR
    // for every token failure (C parity), never VD_STATUS_STALE_EPOCH.
    let ctx = test_context("osd-token");
    let mut backend = Backend::new(ctx.clone());
    let payload = UNKNOWN_TOKEN.to_le_bytes().to_vec();
    let (status, _) = reply_of(backend.handle(&ctx, CMD_OSD_INIT, &payload));
    assert_eq!(status, STATUS_ERROR);
    let mut rect_payload = payload.clone();
    rect_payload.extend_from_slice(&i32_payload(&[0, 0, 0, 0, 1, 1]));
    let (status, _) = reply_of(backend.handle(&ctx, CMD_OSD_SET_RECT, &rect_payload));
    assert_eq!(status, STATUS_ERROR);
}

#[test]
fn test_osd_commands_without_session_return_status_error() {
    // No OSD session and no live VI: every OSD command is STATUS_ERROR and
    // nothing is recorded (precondition failures do not need recording).
    let ctx = test_context("osd-no-session");
    let mut backend = Backend::new(ctx.clone());
    let token = UNKNOWN_TOKEN.to_le_bytes().to_vec();

    let init = token.clone();
    assert_eq!(
        reply_of(backend.handle(&ctx, CMD_OSD_INIT, &init)).0,
        STATUS_ERROR
    );

    let mut rect = token.clone();
    rect.extend_from_slice(&i32_payload(&[0, 0, 0, 0, 8, 8]));
    assert_eq!(
        reply_of(backend.handle(&ctx, CMD_OSD_SET_RECT, &rect)).0,
        STATUS_ERROR
    );

    let mut draw = i32_payload(&[0, 0, 0, 0]);
    draw.extend_from_slice(&1u16.to_le_bytes());
    draw.extend_from_slice(&0x0041u16.to_le_bytes());
    assert_eq!(
        reply_of(backend.handle(&ctx, CMD_OSD_DRAW_STR, &draw)).0,
        STATUS_ERROR
    );

    let enable = i32_payload(&[0, 0, 1]);
    assert_eq!(
        reply_of(backend.handle(&ctx, CMD_OSD_SET_ENABLE, &enable)).0,
        STATUS_ERROR
    );

    let style = i32_payload(&[1, 2, 2, 80]);
    assert_eq!(
        reply_of(backend.handle(&ctx, CMD_OSD_SET_STYLE, &style)).0,
        STATUS_ERROR
    );

    assert!(backend.last_error.is_none());
}

#[test]
fn test_osd_short_payloads_return_status_error() {
    let ctx = test_context("osd-short");
    let mut backend = Backend::new(ctx.clone());
    assert_eq!(
        reply_of(backend.handle(&ctx, CMD_OSD_INIT, &[0u8; 7])).0,
        STATUS_ERROR
    );
    assert_eq!(
        reply_of(backend.handle(&ctx, CMD_OSD_SET_RECT, &[0u8; 31])).0,
        STATUS_ERROR
    );
    assert_eq!(
        reply_of(backend.handle(&ctx, CMD_OSD_DRAW_STR, &[0u8; 17])).0,
        STATUS_ERROR
    );
    assert_eq!(
        reply_of(backend.handle(&ctx, CMD_OSD_SET_ENABLE, &[0u8; 11])).0,
        STATUS_ERROR
    );
    assert_eq!(
        reply_of(backend.handle(&ctx, CMD_OSD_SET_STYLE, &[0u8; 15])).0,
        STATUS_ERROR
    );
}
