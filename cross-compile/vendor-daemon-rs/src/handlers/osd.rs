//! OSD command handlers.
//!
//! The wire handlers mirror C `handlers_osd.c`: length checks first, then
//! object resolution (`OSD_INIT` and `OSD_SET_RECT` resolve the 8-byte VI
//! token and answer `STATUS_ERROR` for a bad token, never the stale-epoch
//! code the VI commands use), then the SDK call. The SDK has one canvas per
//! channel, so the wire rect (0..=2, as C accepts) is validated and mapped
//! to the channel canvas. Every session command answers `STATUS_ERROR`
//! while no OSD session is open; SDK failures record the daemon last error,
//! invalid inputs do not.

#[cfg(test)]
mod tests;

use std::path::Path;

use anyka_sdk::osd::{Font, Osd, OsdChannel, OsdStyle};

use crate::backend::{Backend, BackendObject};
use crate::handlers::decode;
use crate::object::ObjectKind;
use crate::protocol::{
    CMD_OSD_DRAW_STR, CMD_OSD_INIT, CMD_OSD_SET_ENABLE, CMD_OSD_SET_RECT, CMD_OSD_SET_STYLE,
    STATUS_ERROR, STATUS_OK,
};
use crate::server::CommandOutcome;

/// The fixed 16px ASCII font the C daemon loads (`handlers_osd.c`).
const FONT_PATH: &str = "/usr/local/ak_font_16.bin";
const FONT_SIZE: u16 = 16;
/// Largest valid OSD rect (0..=2), as C `OSD_MAX_RECT`; the channel bound
/// lives in [`channel_of`].
const MAX_RECT: i32 = 2;
/// `CMD_OSD_DRAW_STR` glyph bound (C `OSD_MAX_GLYPHS`).
const MAX_GLYPHS: usize = 128;

/// A `STATUS_ERROR` reply with no payload.
fn error_reply() -> CommandOutcome {
    CommandOutcome::Reply {
        status: STATUS_ERROR,
        payload: Vec::new(),
    }
}

/// Map the wire channel (0 main, 1 sub) to the SDK canvas; C validates the
/// same bound in `osd_args_valid`.
pub(crate) fn channel_of(value: i32) -> Option<OsdChannel> {
    match value {
        0 => Some(OsdChannel::Main),
        1 => Some(OsdChannel::Sub),
        _ => None,
    }
}

/// The wire rect bound C enforces (`osd_args_valid`).
fn rect_valid(rect: i32) -> bool {
    (0..=MAX_RECT).contains(&rect)
}

/// The validated `CMD_OSD_SET_RECT` arguments: the channel canvas and the
/// signed origin and non-negative size.
#[derive(Debug, PartialEq)]
pub(crate) struct SetRect {
    /// Main (0) or sub (1) channel canvas.
    pub channel: OsdChannel,
    /// Signed x origin.
    pub x: i32,
    /// Signed y origin.
    pub y: i32,
    /// Canvas width in pixels.
    pub width: u32,
    /// Canvas height in pixels.
    pub height: u32,
}

/// Decode and validate the 32-byte `CMD_OSD_SET_RECT` payload: an 8-byte VI
/// token, then channel, rect, x, y, w, h. Channel must be 0..=1 and rect
/// 0..=2 (C `osd_args_valid`); the rect is validated then dropped — the SDK
/// has one canvas per channel. `w`/`h` must be non-negative. Returns `None`
/// for a short payload or a bad value.
pub(crate) fn set_rect_args(payload: &[u8]) -> Option<(u64, SetRect)> {
    if payload.len() < 32 {
        return None;
    }
    let token = decode::u64_at(payload, 0)?;
    let channel = channel_of(decode::i32_at(payload, 8)?)?;
    if !rect_valid(decode::i32_at(payload, 12)?) {
        return None;
    }
    let x = decode::i32_at(payload, 16)?;
    let y = decode::i32_at(payload, 20)?;
    let width = u32::try_from(decode::i32_at(payload, 24)?).ok()?;
    let height = u32::try_from(decode::i32_at(payload, 28)?).ok()?;
    Some((
        token,
        SetRect {
            channel,
            x,
            y,
            width,
            height,
        },
    ))
}

/// The validated `CMD_OSD_DRAW_STR` arguments: the channel canvas, the
/// signed origin, and the decoded glyphs.
#[derive(Debug, PartialEq)]
pub(crate) struct DrawStr {
    /// Main (0) or sub (1) channel canvas.
    pub channel: OsdChannel,
    /// Signed x origin.
    pub x: i32,
    /// Signed y origin.
    pub y: i32,
    /// The little-endian glyph codes.
    pub glyphs: Vec<u16>,
}

/// Decode and validate the `CMD_OSD_DRAW_STR` payload: channel, rect, x, y,
/// then a little-endian `u16` glyph count at offset 16 and that many
/// glyphs. Channel 0..=1, rect 0..=2, count 1..=128, and the glyph bytes
/// must be fully present (`18 + 2 * count <= len`); extra trailing bytes are
/// ignored, as in C.
pub(crate) fn draw_str_args(payload: &[u8]) -> Option<DrawStr> {
    if payload.len() < 18 {
        return None;
    }
    let channel = channel_of(decode::i32_at(payload, 0)?)?;
    if !rect_valid(decode::i32_at(payload, 4)?) {
        return None;
    }
    let x = decode::i32_at(payload, 8)?;
    let y = decode::i32_at(payload, 12)?;
    let count = usize::from(decode::u16_at(payload, 16)?);
    if count == 0 || count > MAX_GLYPHS {
        return None;
    }
    if payload.len() < 18 + count * 2 {
        return None;
    }
    let mut glyphs = Vec::with_capacity(count);
    for index in 0..count {
        glyphs.push(decode::u16_at(payload, 18 + index * 2)?);
    }
    Some(DrawStr {
        channel,
        x,
        y,
        glyphs,
    })
}

/// Decode and validate the 12-byte `CMD_OSD_SET_ENABLE` payload: channel,
/// rect, enable. Any nonzero `enable` means on, as in C.
pub(crate) fn enable_args(payload: &[u8]) -> Option<(OsdChannel, i32)> {
    if payload.len() < 12 {
        return None;
    }
    let channel = channel_of(decode::i32_at(payload, 0)?)?;
    if !rect_valid(decode::i32_at(payload, 4)?) {
        return None;
    }
    Some((channel, decode::i32_at(payload, 8)?))
}

/// Decode and validate the 16-byte `CMD_OSD_SET_STYLE` payload: front,
/// background, and edge palette indices (0..=15) and blend alpha (1..=100),
/// exactly as C checks before its vendor calls.
pub(crate) fn style_args(payload: &[u8]) -> Option<OsdStyle> {
    if payload.len() < 16 {
        return None;
    }
    let foreground = decode::i32_at(payload, 0)?;
    let background = decode::i32_at(payload, 4)?;
    let edge = decode::i32_at(payload, 8)?;
    let alpha = decode::i32_at(payload, 12)?;
    if !(0..=15).contains(&foreground)
        || !(0..=15).contains(&background)
        || !(0..=15).contains(&edge)
        || !(1..=100).contains(&alpha)
    {
        return None;
    }
    Some(OsdStyle {
        foreground: foreground as u8,
        background: background as u8,
        edge: edge as u8,
        alpha: alpha as u8,
    })
}

/// `CMD_OSD_INIT`: open a fresh OSD session against the live VI.
///
/// Mirrors C `handle_osd_init`: resolve the VI token (`STATUS_ERROR` for a
/// bad token), drop any previous session, load the fixed font, open the
/// session, and reply with the two channel dims as four `i32`s. A failure
/// leaves no partial session; font/open failures record the last error.
pub(crate) fn init(backend: &mut Backend, payload: &[u8]) -> CommandOutcome {
    let Some(token) = decode::u64_at(payload, 0) else {
        return error_reply();
    };
    let vi = match backend.objects.resolve(token, ObjectKind::Vi) {
        Ok(BackendObject::Vi(vi)) => vi.clone(),
        _ => return error_reply(),
    };
    let Some(pool) = backend.ion_pool.clone() else {
        return error_reply();
    };
    // Drop any previous session before building the new one: `Osd` allows a
    // single session per process, and a failed re-init must not leave the
    // old overlay alive beside the new one.
    backend.osd = None;
    let font = match Font::load(Path::new(FONT_PATH), FONT_SIZE) {
        Ok(font) => font,
        Err(err) => {
            backend.record_error(CMD_OSD_INIT, &err);
            return error_reply();
        }
    };
    match Osd::open(pool, font, &vi) {
        Ok(osd) => {
            let main = osd.channel_dims(OsdChannel::Main);
            let sub = osd.channel_dims(OsdChannel::Sub);
            backend.osd = Some(osd);
            CommandOutcome::Reply {
                status: STATUS_OK,
                payload: decode::i32_payload(&[
                    main.width as i32,
                    main.height as i32,
                    sub.width as i32,
                    sub.height as i32,
                ]),
            }
        }
        Err(err) => {
            backend.record_error(CMD_OSD_INIT, &err);
            error_reply()
        }
    }
}

/// `CMD_OSD_SET_RECT`: position and size the channel canvas.
pub(crate) fn set_rect(backend: &mut Backend, payload: &[u8]) -> CommandOutcome {
    let Some((token, args)) = set_rect_args(payload) else {
        return error_reply();
    };
    // The VI token is a liveness check only: C resolves it and passes the
    // handle through, while the SDK canvas belongs to the OSD session.
    if backend.objects.resolve(token, ObjectKind::Vi).is_err() {
        return error_reply();
    }
    let result = {
        let Some(osd) = backend.osd.as_mut() else {
            return error_reply();
        };
        osd.set_rect(args.channel, args.x, args.y, args.width, args.height)
    };
    match result {
        Ok(()) => CommandOutcome::Reply {
            status: STATUS_OK,
            payload: Vec::new(),
        },
        Err(err) => {
            backend.record_error(CMD_OSD_SET_RECT, &err);
            error_reply()
        }
    }
}

/// `CMD_OSD_DRAW_STR`: draw ASCII glyphs into the channel canvas.
pub(crate) fn draw_str(backend: &mut Backend, payload: &[u8]) -> CommandOutcome {
    let Some(args) = draw_str_args(payload) else {
        return error_reply();
    };
    let result = {
        let Some(osd) = backend.osd.as_mut() else {
            return error_reply();
        };
        osd.draw_str(args.channel, args.x, args.y, &args.glyphs)
    };
    match result {
        Ok(()) => CommandOutcome::Reply {
            status: STATUS_OK,
            payload: Vec::new(),
        },
        Err(err) => {
            backend.record_error(CMD_OSD_DRAW_STR, &err);
            error_reply()
        }
    }
}

/// `CMD_OSD_SET_ENABLE`: enable or disable the channel overlay.
pub(crate) fn set_enable(backend: &mut Backend, payload: &[u8]) -> CommandOutcome {
    let Some((channel, enable)) = enable_args(payload) else {
        return error_reply();
    };
    let result = {
        let Some(osd) = backend.osd.as_mut() else {
            return error_reply();
        };
        osd.set_enabled(channel, enable != 0)
    };
    match result {
        Ok(()) => CommandOutcome::Reply {
            status: STATUS_OK,
            payload: Vec::new(),
        },
        Err(err) => {
            backend.record_error(CMD_OSD_SET_ENABLE, &err);
            error_reply()
        }
    }
}

/// `CMD_OSD_SET_STYLE`: set the palette indices and blend alpha used by the
/// next draws.
pub(crate) fn set_style(backend: &mut Backend, payload: &[u8]) -> CommandOutcome {
    let Some(style) = style_args(payload) else {
        return error_reply();
    };
    let result = {
        let Some(osd) = backend.osd.as_mut() else {
            return error_reply();
        };
        osd.set_style(style)
    };
    match result {
        Ok(()) => CommandOutcome::Reply {
            status: STATUS_OK,
            payload: Vec::new(),
        },
        Err(err) => {
            backend.record_error(CMD_OSD_SET_STYLE, &err);
            error_reply()
        }
    }
}
