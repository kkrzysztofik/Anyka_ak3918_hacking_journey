// SPDX-License-Identifier: GPL-3.0-or-later
//! Daemon-facing ISP control policies ported from the vendor daemon's ISP
//! handlers (`vendor-daemon/src/handlers_isp.c`) and libplat's ISP layer
//! (`anyka_reference/platform/libplat/src/vi/isp_basic.c`).
//!
//! Every function here reproduces one vendor policy: the effect setters keep
//! the vendor's offset bookkeeping and clamp behaviour, the day/night switch
//! keeps the vendor's module-cache and effect re-application order, and the
//! attribute get/set functions keep the daemon's read-modify-write and
//! profile-restore semantics. Deviations from the vendor code are called out
//! in comments and reported to the integrator.

use std::fs;
use std::io;
use std::mem::size_of;
use std::path::Path;

use crate::isp::config::STYLE_ID_PATH;
use crate::isp::{DAY_SUBFILE_ID, IspError, IspPort, NIGHT_SUBFILE_ID, SensorCfg, modules};
use crate::sys::isp::{
    AK_ISP_GET_AE, AK_ISP_GET_AE_RUN_INFO, AK_ISP_GET_AWB_STAT_INFO, AK_ISP_GET_FRAME_RATE,
    AK_ISP_GET_MWB, AK_ISP_GET_SENSOR_FPS, AK_ISP_GET_SHARP, AK_ISP_GET_WDR, AK_ISP_GET_YUV_EFFECT,
    AK_ISP_SET_AE, AK_ISP_SET_MWB, AK_ISP_SET_SENSOR_FPS, AK_ISP_SET_SHARP, AK_ISP_SET_WB_TYPE,
    AK_ISP_SET_WDR, AK_ISP_SET_YUV_EFFECT, AK_ISP_VP_GET_BLC, AK_ISP_VP_SET_BLC, IspAeAttr,
    IspAeRunInfo, IspBlcAttr, IspEffectAttr, IspFrameRateAttr, IspMwbAttr, IspWbType,
    attr_from_bytes, attr_to_bytes,
};

/// User-selectable image effects, mirroring the vendor `vpss_effect_type`
/// range the daemon exposes over IPC.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IspEffect {
    /// Chrominance hue rotation.
    Hue,
    /// Luminance adjustment via the AE target.
    Brightness,
    /// Chrominance saturation adjustment.
    Saturation,
    /// Luma contrast adjustment.
    Contrast,
    /// Sharpness LUT scaling.
    Sharpness,
    /// WDR curve blending.
    Wdr,
}

// Vendor ISP module ids this module needs by name (isp_basic.c enum).
const MODULE_BB: u16 = 0;
const MODULE_WDR: u16 = 10;
const MODULE_SHARP: u16 = 11;
const MODULE_EXP: u16 = 20;
const MODULE_MISC: u16 = 21;

// Module header and attribute geometry, verified against ak_isp_drv.h:
// SHARP_ATTR is 2 + 10*1106 bytes, WDR_ATTR 2 + 10*996, and the manual
// tables start after the 2-byte mode flag.
const MODULE_HEADER_SIZE: usize = 4;
const SHARP_ATTR_SIZE: usize = 11_062;
const SHARP_STRUCT_SIZE: usize = 1_106;
const SHARP_MF_LUT_OFFSET: usize = 20;
const SHARP_HF_LUT_OFFSET: usize = 532;
const SHARP_LINKAGE_BASE: usize = 1_108;
const SHARP_MF_LUT_IN_STRUCT: usize = 18;
const SHARP_HF_LUT_IN_STRUCT: usize = 530;
const SHARP_LUT_LEN: usize = 512;
const WDR_ATTR_SIZE: usize = 9_962;
const WDR_STRUCT_SIZE: usize = 996;
const WDR_LINKAGE_BASE: usize = 998;
const WDR_MANUAL_TB_BASE: usize = 18;
const WDR_TB_BASE_IN_STRUCT: usize = 16;
const WDR_TB_LEN: usize = 130;
const WDR_TABLES: usize = 6;
const AWB_STAT_SIZE: usize = 196;
const AWB_TOTAL_CNT_OFFSET: usize = 120;

/// Vendor `default_wdr_para`: a linear 0..1024 ramp with 1023 as the last
/// entry (isp_basic.c:175).
const fn default_wdr_para() -> [u16; 65] {
    let mut table = [0u16; 65];
    let mut index = 0;
    while index < 64 {
        table[index] = (index * 16) as u16;
        index += 1;
    }
    table[64] = 1023;
    table
}
const DEFAULT_WDR_PARA: [u16; 65] = default_wdr_para();

/// User effect offsets, mirroring the vendor `struct effect_offset`.
#[derive(Debug, Default, Clone, Copy)]
struct EffectOffsets {
    hue: i32,
    brightness: i32,
    saturation: i32,
    contrast: i32,
    sharp: i32,
    wdr: i32,
}

/// Cached anti-flicker defaults from the EXP module, mirroring the vendor's
/// `struct isp_anti_flicker`. The vendor `force_flag` is only set by its
/// `isp_set_force_flag`, which no SDK-reachable path calls, so the SDK keeps
/// it permanently false and never restores `default_exp_time_min`.
#[derive(Debug, Default, Clone, Copy)]
struct AntiFlicker {
    default_exp_time_min: u32,
    default_exp_step: u32,
}

/// Policy state shared by all control calls on one ISP session.
#[derive(Debug, Default)]
pub(crate) struct ControlState {
    effects: EffectOffsets,
    sharp_attr: Option<Vec<u8>>,
    wdr_attr: Option<Vec<u8>>,
    blc_profile: Option<IspBlcAttr>,
    blc_manual: bool,
    anti_flicker: AntiFlicker,
    power_hz: i32,
}

impl ControlState {
    /// Fresh state; the vendor starts with a 50 Hz power line frequency.
    pub(crate) fn new() -> Self {
        Self {
            power_hz: 50,
            ..Self::default()
        }
    }
}

fn ioctl_err(operation: &'static str, source: io::Error) -> IspError {
    IspError::Ioctl { operation, source }
}

fn read_attr<T: Copy>(
    port: &mut dyn IspPort,
    command: u32,
    operation: &'static str,
) -> Result<T, IspError> {
    let mut buffer = vec![0u8; size_of::<T>()];
    port.isp_ioctl_read(command, &mut buffer)
        .map_err(|source| ioctl_err(operation, source))?;
    attr_from_bytes::<T>(&buffer).map_err(|source| ioctl_err(operation, source))
}

fn write_attr<T: Copy>(
    port: &mut dyn IspPort,
    command: u32,
    attr: &T,
    operation: &'static str,
) -> Result<(), IspError> {
    port.isp_ioctl_write(command, &attr_to_bytes(attr))
        .map_err(|source| ioctl_err(operation, source))
}

/// Little-endian u32 at `at`; callers guard the slice length.
fn le_u32_at(bytes: &[u8], at: usize) -> u32 {
    let mut buffer = [0u8; 4];
    buffer.copy_from_slice(&bytes[at..at + 4]);
    u32::from_le_bytes(buffer)
}

/// Vendor effect scaling coefficient: `((value + 50) * 1024) / 50.0`
/// truncated to int.
fn scale_coeff(value: i32) -> i32 {
    (((value + 50) * 1024) as f64 / 50.0) as i32
}

/// Applies one user effect with the vendor's range check and dispatch.
pub(crate) fn set_effect(
    state: &mut ControlState,
    port: &mut dyn IspPort,
    effect: IspEffect,
    value: i32,
) -> Result<(), IspError> {
    if !(-50..=50).contains(&value) {
        return Err(IspError::ControlRejected("effect value outside [-50, 50]"));
    }
    match effect {
        IspEffect::Hue => set_hue(port, &mut state.effects, value),
        IspEffect::Brightness => set_brightness(port, &mut state.effects, value),
        IspEffect::Saturation => set_saturation(port, &mut state.effects, value),
        IspEffect::Contrast => set_contrast(port, &mut state.effects, value),
        IspEffect::Sharpness => set_sharp(state, port, value),
        IspEffect::Wdr => set_wdr(state, port, value),
    }
}

/// Vendor `set_hue`: rotate uv_b around the stored default, clamping the
/// result to [-256, 255].
fn set_hue(
    port: &mut dyn IspPort,
    effects: &mut EffectOffsets,
    value: i32,
) -> Result<(), IspError> {
    let mut attr =
        read_attr::<IspEffectAttr>(port, AK_ISP_GET_YUV_EFFECT, "AK_ISP_GET_YUV_EFFECT")?;
    let default_val = i64::from(attr.uv_b) - i64::from(effects.hue);
    let tmp = if default_val + i64::from(value) > 255 {
        255 - default_val
    } else if default_val + i64::from(value) < -256 {
        -256 - default_val
    } else {
        i64::from(value)
    };
    attr.uv_b = (default_val + tmp) as i16;
    write_attr(port, AK_ISP_SET_YUV_EFFECT, &attr, "AK_ISP_SET_YUV_EFFECT")?;
    effects.hue = tmp as i32;
    Ok(())
}

/// Vendor `set_saturation`: same shape as hue but the lower clamp is 0.
fn set_saturation(
    port: &mut dyn IspPort,
    effects: &mut EffectOffsets,
    value: i32,
) -> Result<(), IspError> {
    let mut attr =
        read_attr::<IspEffectAttr>(port, AK_ISP_GET_YUV_EFFECT, "AK_ISP_GET_YUV_EFFECT")?;
    let default_val = i64::from(attr.uv_a) - i64::from(effects.saturation);
    let tmp = if default_val + i64::from(value) > 255 {
        255 - default_val
    } else if default_val + i64::from(value) < 0 {
        -default_val
    } else {
        i64::from(value)
    };
    attr.uv_a = (default_val + tmp) as i16;
    write_attr(port, AK_ISP_SET_YUV_EFFECT, &attr, "AK_ISP_SET_YUV_EFFECT")?;
    effects.saturation = tmp as i32;
    Ok(())
}

/// Vendor `set_brightness`: rotate the AE target luminance, clamping to
/// [0, u32::MAX].
fn set_brightness(
    port: &mut dyn IspPort,
    effects: &mut EffectOffsets,
    value: i32,
) -> Result<(), IspError> {
    let mut attr = read_attr::<IspAeAttr>(port, AK_ISP_GET_AE, "AK_ISP_GET_AE")?;
    let default_val = i64::from(attr.target_lumiance) - i64::from(effects.brightness);
    let tmp = if default_val + i64::from(value) > i64::from(u32::MAX) {
        i64::from(u32::MAX) - default_val
    } else if default_val + i64::from(value) < 0 {
        -default_val
    } else {
        i64::from(value)
    };
    attr.target_lumiance = (default_val + tmp) as u32;
    write_attr(port, AK_ISP_SET_AE, &attr, "AK_ISP_SET_AE")?;
    effects.brightness = tmp as i32;
    Ok(())
}

/// Vendor `set_contrast`: rotate y_a and re-derive y_b whenever the y_b
/// swing leaves [-128, 127]. C integer division truncates toward zero, which
/// matches Rust's `/` on signed integers.
fn set_contrast(
    port: &mut dyn IspPort,
    effects: &mut EffectOffsets,
    value: i32,
) -> Result<(), IspError> {
    let mut attr =
        read_attr::<IspEffectAttr>(port, AK_ISP_GET_YUV_EFFECT, "AK_ISP_GET_YUV_EFFECT")?;
    let default_val = i64::from(attr.y_a) - i64::from(effects.contrast);
    let default_y_b = i64::from(attr.y_b) + i64::from(effects.contrast) * 2;
    let mut tmp = if default_val + i64::from(value) > 255 {
        255 - default_val
    } else if default_val + i64::from(value) < 0 {
        -default_val
    } else {
        i64::from(value)
    };
    if default_y_b - tmp * 2 < -128 {
        tmp = (default_y_b + 128) / 2;
    } else if default_y_b - tmp * 2 > 127 {
        tmp = (default_y_b - 127) / 2;
    }
    // The vendor assigns through u16/i16, so out-of-range values wrap; the
    // casts reproduce that faithfully.
    attr.y_a = (default_val + tmp) as u16;
    attr.y_b = (default_y_b - tmp * 2) as i16;
    write_attr(port, AK_ISP_SET_YUV_EFFECT, &attr, "AK_ISP_SET_YUV_EFFECT")?;
    effects.contrast = tmp as i32;
    Ok(())
}

/// Scales one 256-entry i16 LUT region by `coeff >> 10`, clamped to
/// [-256, 255] like the vendor's sharp path.
fn scale_lut_region(region: &mut [u8], coeff: i32) {
    debug_assert_eq!(region.len(), SHARP_LUT_LEN);
    for index in 0..256 {
        let at = index * 2;
        let value = i16::from_le_bytes([region[at], region[at + 1]]) as i64;
        let scaled = ((value * i64::from(coeff)) >> 10).clamp(-256, 255);
        let bytes = scaled.to_le_bytes();
        region[at] = bytes[0];
        region[at + 1] = bytes[1];
    }
}

/// Vendor `set_sharp`: scale every sharpness LUT from the cached attribute.
///
/// Deviation: the vendor ignores a failed attribute read and keeps scaling a
/// zeroed cache; the SDK reports the ioctl error and leaves the cache empty
/// so the next call retries.
fn set_sharp(state: &mut ControlState, port: &mut dyn IspPort, value: i32) -> Result<(), IspError> {
    let base: Vec<u8> = if let Some(buffer) = state.sharp_attr.as_ref() {
        buffer.clone()
    } else {
        let mut buffer = vec![0u8; SHARP_ATTR_SIZE];
        port.isp_ioctl_read(AK_ISP_GET_SHARP, &mut buffer)
            .map_err(|source| ioctl_err("AK_ISP_GET_SHARP", source))?;
        state.sharp_attr = Some(buffer.clone());
        buffer
    };
    let coeff = scale_coeff(value);
    let mut effect = base;
    scale_lut_region(
        &mut effect[SHARP_MF_LUT_OFFSET..SHARP_MF_LUT_OFFSET + SHARP_LUT_LEN],
        coeff,
    );
    scale_lut_region(
        &mut effect[SHARP_HF_LUT_OFFSET..SHARP_HF_LUT_OFFSET + SHARP_LUT_LEN],
        coeff,
    );
    for link in 0..9 {
        let link_base = SHARP_LINKAGE_BASE + link * SHARP_STRUCT_SIZE;
        scale_lut_region(
            &mut effect[link_base + SHARP_MF_LUT_IN_STRUCT..][..SHARP_LUT_LEN],
            coeff,
        );
        scale_lut_region(
            &mut effect[link_base + SHARP_HF_LUT_IN_STRUCT..][..SHARP_LUT_LEN],
            coeff,
        );
    }
    state.effects.sharp = value;
    port.isp_ioctl_write(AK_ISP_SET_SHARP, &effect)
        .map_err(|source| ioctl_err("AK_ISP_SET_SHARP", source))
}

/// Blends one 65-entry u16 WDR table with `default_wdr_para` the vendor way:
/// `(area * coeff + para * (1024 - coeff)) >> 10`, assigned through u16 (so
/// large products wrap), then clamped to 1023.
fn scale_wdr_table(table: &mut [u8], coeff: i32) {
    debug_assert_eq!(table.len(), WDR_TB_LEN);
    for (index, para) in DEFAULT_WDR_PARA.iter().enumerate() {
        let at = index * 2;
        let area = u16::from_le_bytes([table[at], table[at + 1]]) as i64;
        let mixed = (area * i64::from(coeff) + i64::from(*para) * (1024 - i64::from(coeff))) >> 10;
        // The vendor assigns through T_U16; the cast reproduces the wrap.
        let clamped = (mixed as u16).min(1023);
        let bytes = clamped.to_le_bytes();
        table[at] = bytes[0];
        table[at + 1] = bytes[1];
    }
}

/// Vendor `set_wdr`: blend every WDR curve with the default parameter ramp.
///
/// Deviation: same cache-read error policy as [`set_sharp`].
fn set_wdr(state: &mut ControlState, port: &mut dyn IspPort, value: i32) -> Result<(), IspError> {
    let base: Vec<u8> = if let Some(buffer) = state.wdr_attr.as_ref() {
        buffer.clone()
    } else {
        let mut buffer = vec![0u8; WDR_ATTR_SIZE];
        port.isp_ioctl_read(AK_ISP_GET_WDR, &mut buffer)
            .map_err(|source| ioctl_err("AK_ISP_GET_WDR", source))?;
        state.wdr_attr = Some(buffer.clone());
        buffer
    };
    let coeff = scale_coeff(value);
    let mut effect = base;
    for table in 0..WDR_TABLES {
        scale_wdr_table(
            &mut effect[WDR_MANUAL_TB_BASE + table * WDR_TB_LEN..][..WDR_TB_LEN],
            coeff,
        );
        for link in 0..9 {
            let at = WDR_LINKAGE_BASE
                + link * WDR_STRUCT_SIZE
                + WDR_TB_BASE_IN_STRUCT
                + table * WDR_TB_LEN;
            scale_wdr_table(&mut effect[at..][..WDR_TB_LEN], coeff);
        }
    }
    state.effects.wdr = value;
    port.isp_ioctl_write(AK_ISP_SET_WDR, &effect)
        .map_err(|source| ioctl_err("AK_ISP_SET_WDR", source))
}

/// Records what a module apply teaches the policy caches, mirroring the
/// vendor's `isp_set_attr` EXP case and the switch/init module-cache copies.
///
/// `original_len` is the on-disk module length: the vendor only caches when
/// the original module is large enough to hold the full attribute, so v3
/// modules never populate the caches.
pub(crate) fn note_module(
    state: &mut ControlState,
    module_id: u16,
    original_len: usize,
    normalized: &[u8],
) {
    let payload_at = MODULE_HEADER_SIZE;
    match module_id {
        MODULE_SHARP
            if original_len >= payload_at + SHARP_ATTR_SIZE
                && normalized.len() >= payload_at + SHARP_ATTR_SIZE =>
        {
            state.sharp_attr = Some(normalized[payload_at..payload_at + SHARP_ATTR_SIZE].to_vec());
        }
        MODULE_WDR
            if original_len >= payload_at + WDR_ATTR_SIZE
                && normalized.len() >= payload_at + WDR_ATTR_SIZE =>
        {
            state.wdr_attr = Some(normalized[payload_at..payload_at + WDR_ATTR_SIZE].to_vec());
        }
        MODULE_EXP if normalized.len() >= 72 => {
            // The AE attribute starts at normalized offset 36 (the module
            // writes six smaller AE sub-attributes first); exp_time_min sits
            // at +4 and exp_step at +32 inside it, i.e. at absolute offsets
            // 40 and 68.
            state.anti_flicker.default_exp_time_min = le_u32_at(normalized, 40);
            state.anti_flicker.default_exp_step = le_u32_at(normalized, 68);
        }
        _ => {}
    }
}

/// Zeroes the anti-flicker cache like the vendor's end-of-init memset, so a
/// fresh startup always recomputes the power-line exposure step.
pub(crate) fn clear_anti_flicker(state: &mut ControlState) {
    state.anti_flicker = AntiFlicker::default();
}

/// Vendor `isp_switch_mode`: apply the target subfile's modules (skipping
/// MISC, which the vendor applies only once at startup), refresh the sharp/
/// WDR/anti-flicker caches from the new module data, then re-apply the saved
/// user effects in the vendor's order.
///
/// Deviations: the vendor discards per-module write errors here and calls
/// `init_fps_info`/`set_exptimemax_by_curfps`/`load_def_awb_step` after the
/// effects; the SDK sets the sensor FPS to the new profile's high rate but
/// has no FPS-switch thread, so `set_exptimemax_by_curfps` and
/// `load_def_awb_step` are still skipped and module write errors are reported
/// instead of swallowed.
pub(crate) fn switch_mode(
    state: &mut ControlState,
    port: &mut dyn IspPort,
    cfg: &SensorCfg,
    night: bool,
) -> Result<(), IspError> {
    let subfile_id = if night {
        NIGHT_SUBFILE_ID
    } else {
        DAY_SUBFILE_ID
    };
    let subfile = cfg
        .subfile(subfile_id)
        .ok_or(IspError::MissingSubfile { subfile_id })?;
    // The vendor's sharp/WDR module caches are per-call locals here, so a
    // mode switch must not carry the previous mode's cached attrs into the
    // next effect call; drop them and let note_module re-cache from the new
    // subfile (a missing module leaves the cache empty for a fresh GET).
    state.sharp_attr = None;
    state.wdr_attr = None;
    for module_id in 0..=23u16 {
        let Some(module) = subfile.modules.iter().find(|module| module.id == module_id) else {
            continue;
        };
        let summary = modules::spec(module_id).ok_or(IspError::UnknownModule { module_id })?;
        let normalized =
            modules::normalize_module(module_id, &module.bytes, subfile.version, summary)?;
        note_module(state, module_id, module.bytes.len(), &normalized);
        if module_id == MODULE_MISC {
            continue;
        }
        let mut blc_written = false;
        for write in summary.writes {
            let begin = usize::from(write.offset);
            let payload = normalized
                .get(begin..begin + usize::from(write.len))
                .ok_or(IspError::ModuleOutOfBounds {
                    module_id,
                    offset: begin,
                })?;
            port.write_module(write.command, payload)
                .map_err(|source| ioctl_err("ISP module write (day/night switch)", source))?;
            if module_id == MODULE_BB {
                blc_written = true;
            }
        }
        if blc_written {
            // The target profile's BLC module replaced the hardware baseline;
            // the cached day profile/manual flag no longer describe it.
            state.blc_manual = false;
            state.blc_profile = None;
        }
    }
    // Save the offsets, zero them, then re-apply the five effects the vendor
    // re-applies; WDR is deliberately not re-applied on a mode switch.
    let effects = std::mem::take(&mut state.effects);
    set_hue(port, &mut state.effects, effects.hue)?;
    set_brightness(port, &mut state.effects, effects.brightness)?;
    set_saturation(port, &mut state.effects, effects.saturation)?;
    set_contrast(port, &mut state.effects, effects.contrast)?;
    set_sharp(state, port, effects.sharp)?;
    init_fps(port)?;
    Ok(())
}

/// Vendor `isp_set_hz`: recompute the AE exposure step for a 50/60 Hz power
/// line frequency, unless the loaded profile pinned `exp_step` to 1.
///
/// Deviation: the SDK validates the frequency up front (the daemon only ever
/// forwards 50 or 60) and uses wrapping multiplication for the vendor's
/// unsigned overflow behaviour.
pub(crate) fn set_power_hz(
    state: &mut ControlState,
    port: &mut dyn IspPort,
    hz: i32,
) -> Result<(), IspError> {
    if hz != 50 && hz != 60 {
        return Err(IspError::ControlRejected(
            "power line frequency must be 50 or 60",
        ));
    }
    let mut fps_buffer = [0u8; 4];
    port.isp_ioctl_read(AK_ISP_GET_SENSOR_FPS, &mut fps_buffer)
        .map_err(|source| ioctl_err("AK_ISP_GET_SENSOR_FPS", source))?;
    let sensor_fps = i32::from_le_bytes(fps_buffer);
    let mut attr = read_attr::<IspAeAttr>(port, AK_ISP_GET_AE, "AK_ISP_GET_AE")?;
    state.power_hz = hz;
    if state.anti_flicker.default_exp_step != 1 {
        attr.exp_step = if state.power_hz == 60 {
            if sensor_fps == 12 || sensor_fps == 13 {
                attr.exp_time_max.wrapping_mul(125) / 1200
            } else {
                // C converts the int fps to unsigned before multiplying.
                attr.exp_time_max.wrapping_mul(sensor_fps as u32) / 120
            }
        } else if sensor_fps == 12 || sensor_fps == 13 {
            attr.exp_time_max.wrapping_mul(125) / 1000
        } else {
            attr.exp_time_max.wrapping_mul(sensor_fps as u32) / 100
        };
    }
    // The vendor's force_flag path never triggers on SDK-reachable code.
    write_attr(port, AK_ISP_SET_AE, &attr, "AK_ISP_SET_AE")
}

/// Daemon BLC policy: read-modify-write with a pristine-profile cache. Level
/// 0 restores the cached profile; 1..=100 lifts every manual black-level
/// offset by `level * 512 / 50` in manual mode. The manual flag flips only
/// after a successful write.
pub(crate) fn set_blc(
    state: &mut ControlState,
    port: &mut dyn IspPort,
    level: i32,
) -> Result<(), IspError> {
    if !(0..=100).contains(&level) {
        return Err(IspError::ControlRejected(
            "BLC level must be within [0, 100]",
        ));
    }
    let mut attr = read_attr::<IspBlcAttr>(port, AK_ISP_VP_GET_BLC, "AK_ISP_VP_GET_BLC")?;
    if !state.blc_manual {
        state.blc_profile = Some(attr);
    }
    if level == 0 && !state.blc_manual {
        // Profile settings already in force; nothing to write.
        return Ok(());
    }
    if level == 0 {
        if let Some(profile) = state.blc_profile {
            attr = profile;
        }
    } else {
        let offset = (level * 512 / 50) as i16;
        // BLC_MODE_MANUAL per the compiled driver's work_mode enum; the
        // vendor header comments describe the opposite mapping.
        attr.blc_mode = 0;
        attr.m_blc.black_level_enable = 1;
        attr.m_blc.bl_r_offset = offset;
        attr.m_blc.bl_gr_offset = offset;
        attr.m_blc.bl_gb_offset = offset;
        attr.m_blc.bl_b_offset = offset;
    }
    write_attr(port, AK_ISP_VP_SET_BLC, &attr, "AK_ISP_VP_SET_BLC")?;
    state.blc_manual = level != 0;
    Ok(())
}

/// Raw BLC attribute bytes, uninterpreted like the daemon's get handler.
pub(crate) fn get_blc(port: &mut dyn IspPort) -> Result<Vec<u8>, IspError> {
    let mut buffer = vec![0u8; size_of::<IspBlcAttr>()];
    port.isp_ioctl_read(AK_ISP_VP_GET_BLC, &mut buffer)
        .map_err(|source| ioctl_err("AK_ISP_VP_GET_BLC", source))?;
    Ok(buffer)
}

/// White-balance mode switch; only manual (0) and auto (1) are valid.
pub(crate) fn set_wb_type(port: &mut dyn IspPort, wb_type: u16) -> Result<(), IspError> {
    if wb_type > 1 {
        return Err(IspError::ControlRejected(
            "WB type must be manual (0) or auto (1)",
        ));
    }
    write_attr(
        port,
        AK_ISP_SET_WB_TYPE,
        &IspWbType { wb_type },
        "AK_ISP_SET_WB_TYPE",
    )
}

/// Daemon MWB policy: replace only the red and blue gains, preserving the
/// green gain and the three offsets via read-modify-write.
pub(crate) fn set_mwb_gains(
    port: &mut dyn IspPort,
    r_gain: u16,
    b_gain: u16,
) -> Result<(), IspError> {
    let mut attr = read_attr::<IspMwbAttr>(port, AK_ISP_GET_MWB, "AK_ISP_GET_MWB")?;
    attr.r_gain = r_gain;
    attr.b_gain = b_gain;
    write_attr(port, AK_ISP_SET_MWB, &attr, "AK_ISP_SET_MWB")
}

/// Raw manual-white-balance attribute bytes.
pub(crate) fn get_mwb(port: &mut dyn IspPort) -> Result<Vec<u8>, IspError> {
    let mut buffer = vec![0u8; size_of::<IspMwbAttr>()];
    port.isp_ioctl_read(AK_ISP_GET_MWB, &mut buffer)
        .map_err(|source| ioctl_err("AK_ISP_GET_MWB", source))?;
    Ok(buffer)
}

/// Current average luminance (the AE run-info first byte).
pub(crate) fn ae_luma(port: &mut dyn IspPort) -> Result<u8, IspError> {
    let mut buffer = vec![0u8; size_of::<IspAeRunInfo>()];
    port.isp_ioctl_read(AK_ISP_GET_AE_RUN_INFO, &mut buffer)
        .map_err(|source| ioctl_err("AK_ISP_GET_AE_RUN_INFO", source))?;
    Ok(buffer[0])
}

/// Raw AE run-info bytes.
pub(crate) fn ae_run_info(port: &mut dyn IspPort) -> Result<Vec<u8>, IspError> {
    let mut buffer = vec![0u8; size_of::<IspAeRunInfo>()];
    port.isp_ioctl_read(AK_ISP_GET_AE_RUN_INFO, &mut buffer)
        .map_err(|source| ioctl_err("AK_ISP_GET_AE_RUN_INFO", source))?;
    Ok(buffer)
}

/// Raw AE attribute bytes. A zero `a_gain_max` means no profile is loaded;
/// returning the zeroed struct would let a later read-modify-write wipe the
/// tuning fields, so the read is rejected like the daemon's.
pub(crate) fn ae_attr(port: &mut dyn IspPort) -> Result<Vec<u8>, IspError> {
    let mut buffer = vec![0u8; size_of::<IspAeAttr>()];
    port.isp_ioctl_read(AK_ISP_GET_AE, &mut buffer)
        .map_err(|source| ioctl_err("AK_ISP_GET_AE", source))?;
    if le_u32_at(&buffer, 24) == 0 {
        return Err(IspError::ControlRejected(
            "AE attributes are unpopulated (a_gain_max=0)",
        ));
    }
    Ok(buffer)
}

/// The ten AWB `total_cnt` readings as signed integers.
pub(crate) fn awb_stat(port: &mut dyn IspPort) -> Result<[i32; 10], IspError> {
    let mut buffer = vec![0u8; AWB_STAT_SIZE];
    port.isp_ioctl_read(AK_ISP_GET_AWB_STAT_INFO, &mut buffer)
        .map_err(|source| ioctl_err("AK_ISP_GET_AWB_STAT_INFO", source))?;
    let mut counts = [0i32; 10];
    for (index, slot) in counts.iter_mut().enumerate() {
        *slot = le_u32_at(&buffer, AWB_TOTAL_CNT_OFFSET + index * 4) as i32;
    }
    Ok(counts)
}

/// Validate the profile's two-level FPS attribute and apply its high rate to
/// the sensor, mirroring `init_fps_info` in the vendor libplat.
///
/// The SDK does not run the vendor FPS-switch thread, so the sensor stays at
/// the high rate; luminance-factor selection still reads the live sensor FPS.
pub(crate) fn init_fps(port: &mut dyn IspPort) -> Result<(), IspError> {
    let fps = read_attr::<IspFrameRateAttr>(port, AK_ISP_GET_FRAME_RATE, "AK_ISP_GET_FRAME_RATE")?;
    if fps.hight_light_frame_rate & 0xffff_ff00 != 0 {
        return Err(IspError::ControlRejected(
            "three-level FPS configuration is not supported",
        ));
    }
    let fps_valid = |value: u32| (5..=30).contains(&value);
    let exp_valid = |value: u32| (100..=65535).contains(&value);
    let gain_valid = |value: u32| (1..=100).contains(&value);
    if !fps_valid(fps.hight_light_frame_rate)
        || !fps_valid(fps.low_light_frame_rate)
        || !exp_valid(fps.hight_light_max_exp_time)
        || !exp_valid(fps.low_light_max_exp_time)
        || !gain_valid(fps.hight_light_to_low_light_gain)
        || !gain_valid(fps.low_light_to_hight_light_gain)
    {
        return Err(IspError::ControlRejected("invalid FPS configuration"));
    }
    port.isp_ioctl_write(
        AK_ISP_SET_SENSOR_FPS,
        &(fps.hight_light_frame_rate as i32).to_le_bytes(),
    )
    .map_err(|source| ioctl_err("AK_ISP_SET_SENSOR_FPS", source))
}

/// Day/night luminance factor with the daemon's full semantics: the vendor's
/// `isp_get_cur_lum_factor` ratio scaled by `raw * 40 / avg_lumi`, with 40
/// substituted for a zero average. Unavailable readings are rejected rather
/// than forwarded as a negative factor (a negative factor would read as
/// "bright" and switch night vision off on an ISP hiccup).
pub(crate) fn lum_factor(port: &mut dyn IspPort) -> Result<i32, IspError> {
    // The vendor caches its FPS config from the frame-rate attribute; the SDK
    // reads it live instead of tracking an FPS thread.
    let fps = read_attr::<IspFrameRateAttr>(port, AK_ISP_GET_FRAME_RATE, "AK_ISP_GET_FRAME_RATE")?;
    if fps.hight_light_max_exp_time == 0 {
        return Err(IspError::ControlRejected(
            "luminance factor unavailable: high-light exposure time is zero",
        ));
    }
    let mut fps_buffer = [0u8; 4];
    port.isp_ioctl_read(AK_ISP_GET_SENSOR_FPS, &mut fps_buffer)
        .map_err(|source| ioctl_err("AK_ISP_GET_SENSOR_FPS", source))?;
    let sensor_fps = i32::from_le_bytes(fps_buffer);
    let run = read_attr::<IspAeRunInfo>(port, AK_ISP_GET_AE_RUN_INFO, "AK_ISP_GET_AE_RUN_INFO")?;
    // Vendor isp_get_cur_lum_factor: reserve 8 decimal places.
    let cur_gain = run.a_gain.wrapping_mul(run.d_gain) >> 8;
    let cur_gain = cur_gain.wrapping_mul(run.isp_d_gain) >> 8;
    let product = cur_gain.wrapping_mul(run.exp_time);
    let fps_exp_time = if sensor_fps == fps.hight_light_frame_rate as i32 {
        fps.hight_light_max_exp_time
    } else if sensor_fps == fps.low_light_frame_rate as i32 {
        fps.low_light_max_exp_time
    } else {
        0
    };
    if fps_exp_time == 0 {
        return Err(IspError::ControlRejected(
            "luminance factor unavailable: current fps matches no configured level",
        ));
    }
    // C stores the u32 attribute field in an int, so the cast wraps exactly
    // like the vendor assignment.
    let raw = product / fps_exp_time as i32;
    if raw <= 0 {
        return Err(IspError::ControlRejected(
            "luminance factor unavailable: AE reading is not positive",
        ));
    }
    let avg = if run.avg_lumi == 0 {
        40
    } else {
        i32::from(run.avg_lumi)
    };
    Ok(raw.wrapping_mul(40) / avg)
}

/// Writes the binary style-id file (one byte), rejecting values that do not
/// fit. The daemon validates the finer-grained style range at its own IPC
/// boundary; the SDK only guarantees the byte round-trip.
pub(crate) fn write_style_id(style: i32) -> Result<(), IspError> {
    if !(0..=255).contains(&style) {
        return Err(IspError::ControlRejected("style id must fit in one byte"));
    }
    write_style_id_at(Path::new(STYLE_ID_PATH), style as u8)
}

/// Path-parameterized [`write_style_id`] for tests.
pub(crate) fn write_style_id_at(path: &Path, style: u8) -> Result<(), IspError> {
    fs::write(path, [style]).map_err(|source| IspError::ConfigIo {
        path: path.to_path_buf(),
        source,
    })
}

#[cfg(test)]
mod tests;
