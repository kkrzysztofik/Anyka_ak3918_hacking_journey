//! ISP command handlers.
//!
//! Every ISP command resolves the sole live VI (the C `isp_first_vi` rule)
//! and answers `STATUS_ERROR` when none is live — ISP payloads carry no
//! token, and C answers `STATUS_ERROR` rather than the stale-epoch code.
//! The payload rules mirror C `handlers_isp.c`: the effect family (plus IR
//! filter, BLC set, WB type, MWB set, power Hz, and style id) requires at
//! least 4 bytes and ignores the rest; GET_BLC/GET_MWB require an exactly
//! empty payload; the AE getters ignore request bytes. Value bounds the C
//! daemon checks before the SDK are enforced here; the SDK checks the
//! effect range itself. SDK failures record the daemon last error;
//! invalid/precondition inputs do not.

#[cfg(test)]
mod tests;

use anyka_sdk::isp::IspEffect;
use anyka_sdk::vi::ViError;

use crate::backend::{Backend, BackendObject};
use crate::handlers::decode;
use crate::object::ObjectKind;
use crate::protocol::{
    CMD_ISP_AE_GET_RUN_INFO, CMD_ISP_GET_AE_ATTR, CMD_ISP_GET_AE_LUMA, CMD_ISP_GET_AWB_STAT,
    CMD_ISP_GET_BLC, CMD_ISP_GET_LUM_FACTOR, CMD_ISP_GET_MWB_ATTR, CMD_ISP_SET_BLC,
    CMD_ISP_SET_BRIGHTNESS, CMD_ISP_SET_CONTRAST, CMD_ISP_SET_HUE, CMD_ISP_SET_IR_FILTER,
    CMD_ISP_SET_MWB_ATTR, CMD_ISP_SET_POWER_HZ, CMD_ISP_SET_SATURATION, CMD_ISP_SET_SHARPNESS,
    CMD_ISP_SET_STYLE_ID, CMD_ISP_SET_WB_TYPE, CMD_ISP_SET_WDR, STATUS_ERROR, STATUS_OK,
};
use crate::server::CommandOutcome;

/// A `STATUS_ERROR` reply with no payload.
fn error_reply() -> CommandOutcome {
    CommandOutcome::Reply {
        status: STATUS_ERROR,
        payload: Vec::new(),
    }
}

/// Map an effect command id to its SDK effect (the C dispatcher's effect
/// table). Returns `None` for commands this module does not route as
/// effects.
pub(crate) fn effect_for(command: i32) -> Option<IspEffect> {
    match command {
        CMD_ISP_SET_BRIGHTNESS => Some(IspEffect::Brightness),
        CMD_ISP_SET_CONTRAST => Some(IspEffect::Contrast),
        CMD_ISP_SET_SATURATION => Some(IspEffect::Saturation),
        CMD_ISP_SET_SHARPNESS => Some(IspEffect::Sharpness),
        CMD_ISP_SET_WDR => Some(IspEffect::Wdr),
        CMD_ISP_SET_HUE => Some(IspEffect::Hue),
        _ => None,
    }
}

/// The C `handle_isp_set_mwb_attr` rule: a little-endian `u32` at offset 0;
/// the low 16 bits are the red gain, the high 16 bits the blue gain.
pub(crate) fn mwb_gains(payload: &[u8]) -> Option<(u16, u16)> {
    let gains = decode::u32_at(payload, 0)?;
    Some((gains as u16, (gains >> 16) as u16))
}

/// BLC levels 0..=100 (C trust boundary: 0 restores the ISP profile).
pub(crate) fn blc_level_valid(level: i32) -> bool {
    (0..=100).contains(&level)
}

/// WB type only the two SDK modes: 0 manual, 1 auto.
pub(crate) fn wb_type_valid(wb_type: i32) -> bool {
    wb_type == 0 || wb_type == 1
}

/// Power-line frequency only 50 and 60 Hz.
pub(crate) fn power_hz_valid(hz: i32) -> bool {
    hz == 50 || hz == 60
}

/// Style id 0..=2 (the binary style file the SDK writes).
pub(crate) fn style_id_valid(style: i32) -> bool {
    (0..=2).contains(&style)
}

/// Resolve the sole live VI and run `call` on it. `None` means no live VI:
/// a precondition failure answered `STATUS_ERROR` without recording, as C
/// `isp_first_vi` does. The table borrow ends before the caller can touch
/// the last-error cell.
fn with_vi<T>(
    backend: &mut Backend,
    call: impl FnOnce(&mut anyka_sdk::vi::Vi) -> Result<T, ViError>,
) -> Option<Result<T, ViError>> {
    let token = backend.live_vi?;
    let result = {
        let Ok(BackendObject::Vi(vi)) = backend.objects.resolve(token, ObjectKind::Vi) else {
            return None;
        };
        call(vi)
    };
    Some(result)
}

/// Map the `with_vi` result to a wire reply: success encodes the value,
/// an SDK failure records the last error, and a missing VI answers
/// `STATUS_ERROR` without recording.
fn reply_with<T>(
    backend: &mut Backend,
    command: i32,
    result: Option<Result<T, ViError>>,
    encode: impl FnOnce(T) -> Vec<u8>,
) -> CommandOutcome {
    match result {
        Some(Ok(value)) => CommandOutcome::Reply {
            status: STATUS_OK,
            payload: encode(value),
        },
        Some(Err(err)) => {
            backend.record_error(command, &err);
            error_reply()
        }
        None => error_reply(),
    }
}

/// Dispatch one ISP command. Every arm validates the payload first (the C
/// order), then resolves the sole live VI, then calls the SDK. The SDK
/// result is bound before the reply so the object-table borrow ends first.
pub(crate) fn handle(backend: &mut Backend, command: i32, payload: &[u8]) -> CommandOutcome {
    match command {
        CMD_ISP_SET_BRIGHTNESS
        | CMD_ISP_SET_CONTRAST
        | CMD_ISP_SET_SATURATION
        | CMD_ISP_SET_SHARPNESS
        | CMD_ISP_SET_WDR
        | CMD_ISP_SET_HUE => {
            // At least 4 bytes; the SDK validates the -50..=50 range.
            let Some(value) = decode::i32_at(payload, 0) else {
                return error_reply();
            };
            let Some(effect) = effect_for(command) else {
                // Unreachable: the arms above are exactly the effect commands.
                return error_reply();
            };
            let result = with_vi(backend, |vi| vi.set_isp_effect(effect, value));
            reply_with(backend, command, result, |_| Vec::new())
        }
        CMD_ISP_SET_IR_FILTER => {
            // C maps any nonzero mode to night, zero to day.
            let Some(mode) = decode::i32_at(payload, 0) else {
                return error_reply();
            };
            let result = with_vi(backend, |vi| vi.set_day_night_mode(mode != 0));
            reply_with(backend, command, result, |_| Vec::new())
        }
        CMD_ISP_SET_BLC => {
            let Some(level) = decode::i32_at(payload, 0) else {
                return error_reply();
            };
            if !blc_level_valid(level) {
                return error_reply();
            }
            let result = with_vi(backend, |vi| vi.set_isp_blc(level));
            reply_with(backend, command, result, |_| Vec::new())
        }
        CMD_ISP_GET_BLC => {
            // C requires an exactly empty request for the getters.
            if !payload.is_empty() {
                return error_reply();
            }
            let result = with_vi(backend, |vi| vi.get_isp_blc());
            reply_with(backend, command, result, |bytes| bytes)
        }
        CMD_ISP_SET_WB_TYPE => {
            let Some(wire) = decode::i32_at(payload, 0) else {
                return error_reply();
            };
            if !wb_type_valid(wire) {
                return error_reply();
            }
            // Validated to 0/1, so the conversion cannot fail.
            let Ok(wb_type) = u16::try_from(wire) else {
                return error_reply();
            };
            let result = with_vi(backend, |vi| vi.set_isp_wb_type(wb_type));
            reply_with(backend, command, result, |_| Vec::new())
        }
        CMD_ISP_SET_MWB_ATTR => {
            let Some((r_gain, b_gain)) = mwb_gains(payload) else {
                return error_reply();
            };
            let result = with_vi(backend, |vi| vi.set_isp_mwb_gains(r_gain, b_gain));
            reply_with(backend, command, result, |_| Vec::new())
        }
        CMD_ISP_GET_MWB_ATTR => {
            if !payload.is_empty() {
                return error_reply();
            }
            let result = with_vi(backend, |vi| vi.get_isp_mwb());
            reply_with(backend, command, result, |bytes| bytes)
        }
        // The AE getters ignore the request bytes like C.
        CMD_ISP_GET_AE_LUMA => {
            let result = with_vi(backend, |vi| vi.isp_ae_luma());
            reply_with(backend, command, result, |luma| vec![luma])
        }
        CMD_ISP_GET_LUM_FACTOR => {
            let result = with_vi(backend, |vi| vi.isp_lum_factor());
            reply_with(backend, command, result, |factor| {
                decode::i32_payload(&[factor])
            })
        }
        CMD_ISP_GET_AE_ATTR => {
            let result = with_vi(backend, |vi| vi.isp_ae_attr());
            reply_with(backend, command, result, |bytes| bytes)
        }
        CMD_ISP_GET_AWB_STAT => {
            let result = with_vi(backend, |vi| vi.isp_awb_stat());
            reply_with(backend, command, result, |stat| decode::i32_payload(&stat))
        }
        CMD_ISP_AE_GET_RUN_INFO => {
            let result = with_vi(backend, |vi| vi.isp_ae_run_info());
            reply_with(backend, command, result, |bytes| bytes)
        }
        CMD_ISP_SET_POWER_HZ => {
            let Some(hz) = decode::i32_at(payload, 0) else {
                return error_reply();
            };
            if !power_hz_valid(hz) {
                return error_reply();
            }
            let result = with_vi(backend, |vi| vi.set_isp_power_hz(hz));
            reply_with(backend, command, result, |_| Vec::new())
        }
        CMD_ISP_SET_STYLE_ID => {
            let Some(style) = decode::i32_at(payload, 0) else {
                return error_reply();
            };
            if !style_id_valid(style) {
                return error_reply();
            }
            let result = with_vi(backend, |vi| vi.set_isp_style_id(style));
            reply_with(backend, command, result, |_| Vec::new())
        }
        // Not an ISP command; the dispatcher never routes it here.
        _ => error_reply(),
    }
}
