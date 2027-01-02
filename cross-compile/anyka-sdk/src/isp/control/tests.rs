// SPDX-License-Identifier: GPL-3.0-or-later
//! Policy tests for the daemon-facing ISP controls. Every expected value was
//! derived by hand from the vendor C policies in `isp_basic.c` and the
//! vendor daemon's ISP handlers; the fake below stands in for `/dev/isp_char`.

use super::*;
use crate::isp::config::DayConfig;
use crate::isp::{Isp3dNrRef, IspFlipMirror, IspPort, ModuleBlock, SensorCfg};
use crate::sys::isp::*;
use std::collections::HashMap;
use std::io;
use std::path::PathBuf;

/// Fake ISP port: canned read buffers per ioctl command, recorded writes,
/// and optional per-command failures.
#[derive(Default)]
struct FakeControlPort {
    reads: HashMap<u32, Vec<u8>>,
    read_log: Vec<u32>,
    writes: Vec<(u32, Vec<u8>)>,
    fail_read: Option<u32>,
    fail_write: Option<u32>,
}

impl FakeControlPort {
    fn last_write(&self, command: u32) -> Option<&[u8]> {
        self.writes
            .iter()
            .rev()
            .find(|(cmd, _)| *cmd == command)
            .map(|(_, payload)| payload.as_slice())
    }

    fn writes_for(&self, command: u32) -> Vec<&[u8]> {
        self.writes
            .iter()
            .filter(|(cmd, _)| *cmd == command)
            .map(|(_, payload)| payload.as_slice())
            .collect()
    }
}

impl IspPort for FakeControlPort {
    fn write_module(&mut self, command: u32, payload: &[u8]) -> io::Result<()> {
        self.writes.push((command, payload.to_vec()));
        Ok(())
    }

    fn load_sensor(&mut self, _registers: &[u8]) -> io::Result<()> {
        Ok(())
    }

    fn set_3d_nr_ref(&mut self, _attr: &Isp3dNrRef) -> io::Result<()> {
        Ok(())
    }

    fn set_flip_mirror(&mut self, _info: &IspFlipMirror) -> io::Result<()> {
        Ok(())
    }

    fn isp_ioctl_read(&mut self, command: u32, out: &mut [u8]) -> io::Result<()> {
        self.read_log.push(command);
        if self.fail_read == Some(command) {
            return Err(io::Error::from_raw_os_error(libc::EIO));
        }
        match self.reads.get(&command) {
            Some(buffer) if buffer.len() == out.len() => {
                out.copy_from_slice(buffer);
                Ok(())
            }
            Some(_) => Err(io::Error::from_raw_os_error(libc::EINVAL)),
            None => Err(io::Error::from_raw_os_error(libc::ENOTTY)),
        }
    }

    fn isp_ioctl_write(&mut self, command: u32, data: &[u8]) -> io::Result<()> {
        if self.fail_write == Some(command) {
            return Err(io::Error::from_raw_os_error(libc::EIO));
        }
        self.writes.push((command, data.to_vec()));
        // The driver reads back what was last written, so read-modify-write
        // callers see their own write on the next read; reads are keyed by
        // the command's GET counterpart.
        let read_command = match command {
            AK_ISP_SET_YUV_EFFECT => AK_ISP_GET_YUV_EFFECT,
            AK_ISP_SET_AE => AK_ISP_GET_AE,
            AK_ISP_VP_SET_BLC => AK_ISP_VP_GET_BLC,
            AK_ISP_SET_SHARP => AK_ISP_GET_SHARP,
            AK_ISP_SET_WDR => AK_ISP_GET_WDR,
            AK_ISP_SET_MWB => AK_ISP_GET_MWB,
            _ => command,
        };
        if let Some(buffer) = self.reads.get_mut(&read_command)
            && buffer.len() == data.len()
        {
            buffer.copy_from_slice(data);
        }
        Ok(())
    }
}

fn u16_at(bytes: &[u8], offset: usize) -> u16 {
    u16::from_le_bytes([bytes[offset], bytes[offset + 1]])
}

fn i16_at(bytes: &[u8], offset: usize) -> i16 {
    i16::from_le_bytes([bytes[offset], bytes[offset + 1]])
}

fn valid_frame_rate(high_fps: u32) -> Vec<u8> {
    attr_to_bytes(&IspFrameRateAttr {
        hight_light_frame_rate: high_fps,
        hight_light_max_exp_time: 1500,
        hight_light_to_low_light_gain: 24,
        low_light_frame_rate: high_fps,
        low_light_max_exp_time: 1500,
        low_light_to_hight_light_gain: 24,
    })
}

fn effect_buffer(uv_a: i16, uv_b: i16) -> Vec<u8> {
    let attr = IspEffectAttr {
        y_a: 200,
        y_b: 0,
        uv_a,
        uv_b,
        dark_margin_en: 0,
    };
    attr_to_bytes(&attr)
}

fn ae_buffer(target_lumiance: u32, exp_time_max: u32, exp_step: u32) -> Vec<u8> {
    let attr = IspAeAttr {
        target_lumiance,
        exp_time_max,
        exp_step,
        a_gain_max: 24,
        ..Default::default()
    };
    attr_to_bytes(&attr)
}

fn run_info_buffer(
    avg_lumi: u8,
    a_gain: i32,
    d_gain: i32,
    isp_d_gain: i32,
    exp_time: i32,
) -> Vec<u8> {
    let attr = IspAeRunInfo {
        avg_lumi,
        avg_comp: 0,
        darked: 0,
        _pad: 0,
        a_gain,
        d_gain,
        isp_d_gain,
        exp_time,
        a_gain_step: 0,
        d_gain_step: 0,
        isp_d_gain_step: 0,
        exp_time_step: 0,
    };
    attr_to_bytes(&attr)
}

fn v4_module(id: u16, fill: u8) -> ModuleBlock {
    let spec = modules::spec(id).expect("module spec");
    let mut bytes = vec![fill; usize::from(spec.len)];
    bytes[0..2].copy_from_slice(&id.to_le_bytes());
    bytes[2..4].copy_from_slice(&spec.len.to_le_bytes());
    ModuleBlock { id, bytes }
}

fn mode_cfg(day_fill: u8, night_fill: u8) -> SensorCfg {
    let day = DayConfig {
        version: 4,
        modules: vec![
            v4_module(0, day_fill),
            v4_module(11, day_fill),
            v4_module(15, day_fill),
            v4_module(20, day_fill),
            v4_module(21, day_fill),
        ],
        sensor_regs: vec![0; 8],
    };
    let night = DayConfig {
        version: 4,
        modules: vec![
            v4_module(0, night_fill),
            v4_module(11, night_fill),
            v4_module(15, night_fill),
            v4_module(20, night_fill),
            v4_module(21, night_fill),
        ],
        sensor_regs: vec![0; 8],
    };
    SensorCfg::from_parts(
        PathBuf::from("/test/isp_gc1084.conf"),
        0x1084,
        0,
        vec![(DAY_SUBFILE_ID, day), (NIGHT_SUBFILE_ID, night)],
    )
}

#[test]
fn test_set_effect_rejects_values_out_of_range() {
    let mut state = ControlState::new();
    let mut port = FakeControlPort::default();
    for value in [51i32, -51, i32::MAX, i32::MIN] {
        let result = set_effect(&mut state, &mut port, IspEffect::Hue, value);
        assert!(matches!(result, Err(IspError::ControlRejected(_))));
    }
    assert!(port.read_log.is_empty());
    assert!(port.writes.is_empty());
}

#[test]
fn test_set_hue_clamps_upper_bound_and_restores() {
    let mut state = ControlState::new();
    let mut port = FakeControlPort::default();
    port.reads
        .insert(AK_ISP_GET_YUV_EFFECT, effect_buffer(0, 250));
    set_effect(&mut state, &mut port, IspEffect::Hue, 10).expect("hue +10");
    assert_eq!(state.effects.hue, 5);
    let written = port.last_write(AK_ISP_SET_YUV_EFFECT).expect("hue write");
    assert_eq!(i16_at(written, 6), 255);
    set_effect(&mut state, &mut port, IspEffect::Hue, -10).expect("hue -10");
    assert_eq!(state.effects.hue, -10);
    let written = port.last_write(AK_ISP_SET_YUV_EFFECT).expect("hue write 2");
    // default_val = 255 - 5 = 250; 250 - 10 = 240 stays in range.
    assert_eq!(i16_at(written, 6), 240);
}

#[test]
fn test_set_saturation_uses_zero_lower_bound() {
    let mut state = ControlState::new();
    let mut port = FakeControlPort::default();
    port.reads
        .insert(AK_ISP_GET_YUV_EFFECT, effect_buffer(5, 0));
    // Saturation clamps at 0 (not -256 like hue): tmp = -default_val.
    set_effect(&mut state, &mut port, IspEffect::Saturation, -10).expect("saturation");
    assert_eq!(state.effects.saturation, -5);
    let written = port
        .last_write(AK_ISP_SET_YUV_EFFECT)
        .expect("saturation write");
    assert_eq!(i16_at(written, 4), 0);
}

#[test]
fn test_failed_hue_write_keeps_offset_for_retry() {
    let mut state = ControlState::new();
    let mut port = FakeControlPort::default();
    port.reads
        .insert(AK_ISP_GET_YUV_EFFECT, effect_buffer(0, 200));
    port.fail_write = Some(AK_ISP_SET_YUV_EFFECT);
    assert!(matches!(
        set_effect(&mut state, &mut port, IspEffect::Hue, 10),
        Err(IspError::Ioctl {
            operation: "AK_ISP_SET_YUV_EFFECT",
            ..
        })
    ));
    assert_eq!(
        state.effects.hue, 0,
        "failed write must not commit the offset"
    );
    port.fail_write = None;
    set_effect(&mut state, &mut port, IspEffect::Hue, 10).expect("hue retry");
    assert_eq!(state.effects.hue, 10);
    let written = port.last_write(AK_ISP_SET_YUV_EFFECT).expect("hue write");
    assert_eq!(i16_at(written, 6), 210);
}

#[test]
fn test_failed_saturation_write_keeps_offset_for_retry() {
    let mut state = ControlState::new();
    let mut port = FakeControlPort::default();
    port.reads
        .insert(AK_ISP_GET_YUV_EFFECT, effect_buffer(10, 0));
    port.fail_write = Some(AK_ISP_SET_YUV_EFFECT);
    assert!(set_effect(&mut state, &mut port, IspEffect::Saturation, -10).is_err());
    assert_eq!(state.effects.saturation, 0);
    port.fail_write = None;
    set_effect(&mut state, &mut port, IspEffect::Saturation, -10).expect("saturation retry");
    assert_eq!(state.effects.saturation, -10);
    let written = port
        .last_write(AK_ISP_SET_YUV_EFFECT)
        .expect("saturation write");
    assert_eq!(i16_at(written, 4), 0);
}

#[test]
fn test_failed_brightness_write_keeps_offset_for_retry() {
    let mut state = ControlState::new();
    let mut port = FakeControlPort::default();
    port.reads.insert(AK_ISP_GET_AE, ae_buffer(40, 1200, 0));
    port.fail_write = Some(AK_ISP_SET_AE);
    assert!(set_effect(&mut state, &mut port, IspEffect::Brightness, 10).is_err());
    assert_eq!(state.effects.brightness, 0);
    port.fail_write = None;
    set_effect(&mut state, &mut port, IspEffect::Brightness, 10).expect("brightness retry");
    assert_eq!(state.effects.brightness, 10);
    let written = port.last_write(AK_ISP_SET_AE).expect("ae write");
    assert_eq!(
        u32::from_le_bytes(written[40..44].try_into().expect("4 bytes")),
        50
    );
}

#[test]
fn test_failed_contrast_write_keeps_offset_for_retry() {
    let mut state = ControlState::new();
    let mut port = FakeControlPort::default();
    port.reads
        .insert(AK_ISP_GET_YUV_EFFECT, effect_buffer(0, 0));
    port.fail_write = Some(AK_ISP_SET_YUV_EFFECT);
    assert!(set_effect(&mut state, &mut port, IspEffect::Contrast, 10).is_err());
    assert_eq!(state.effects.contrast, 0);
    port.fail_write = None;
    set_effect(&mut state, &mut port, IspEffect::Contrast, 10).expect("contrast retry");
    assert_eq!(state.effects.contrast, 10);
    let written = port
        .last_write(AK_ISP_SET_YUV_EFFECT)
        .expect("contrast write");
    assert_eq!(i16_at(written, 0), 210);
    assert_eq!(i16_at(written, 2), -20);
}

#[test]
fn test_set_brightness_read_modify_write() {
    let mut state = ControlState::new();
    let mut port = FakeControlPort::default();
    port.reads.insert(AK_ISP_GET_AE, ae_buffer(40, 1200, 0));
    set_effect(&mut state, &mut port, IspEffect::Brightness, 10).expect("brightness");
    assert_eq!(state.effects.brightness, 10);
    let written = port.last_write(AK_ISP_SET_AE).expect("ae write");
    assert_eq!(
        u32::from_le_bytes(written[40..44].try_into().expect("4 bytes")),
        50
    );
    // Pull the target below zero, then back up: offsets track the delta.
    // The -100 step exceeds the dispatch range, so it goes through the
    // internal setter directly (the daemon validates the range at its own
    // IPC boundary before calling the vendor effect API).
    set_brightness(&mut port, &mut state.effects, -100).expect("brightness down");
    assert_eq!(state.effects.brightness, -40);
    let written = port.last_write(AK_ISP_SET_AE).expect("ae write 2");
    assert_eq!(
        u32::from_le_bytes(written[40..44].try_into().expect("4 bytes")),
        0
    );
    set_brightness(&mut port, &mut state.effects, 50).expect("brightness up");
    assert_eq!(state.effects.brightness, 50);
    let written = port.last_write(AK_ISP_SET_AE).expect("ae write 3");
    assert_eq!(
        u32::from_le_bytes(written[40..44].try_into().expect("4 bytes")),
        90
    );
}

#[test]
fn test_set_contrast_recomputes_when_y_b_leaves_range() {
    let mut state = ControlState::new();
    let mut port = FakeControlPort::default();
    // y_b = 120 with a -50 step would push y_b below -128... it pushes it
    // above the 127 limit after the recompute: the vendor re-derives the
    // step from default_y_b (C truncating division: (120-127)/2 = -3).
    let attr = IspEffectAttr {
        y_a: 200,
        y_b: 120,
        uv_a: 0,
        uv_b: 0,
        dark_margin_en: 0,
    };
    port.reads
        .insert(AK_ISP_GET_YUV_EFFECT, attr_to_bytes(&attr));
    set_effect(&mut state, &mut port, IspEffect::Contrast, -50).expect("contrast");
    assert_eq!(state.effects.contrast, -3);
    let written = port
        .last_write(AK_ISP_SET_YUV_EFFECT)
        .expect("contrast write");
    assert_eq!(u16_at(written, 0), 197);
    assert_eq!(i16_at(written, 2), 126);
}

#[test]
fn test_set_sharp_zero_is_identity() {
    let mut state = ControlState::new();
    let mut port = FakeControlPort::default();
    let mut base = vec![0u8; SHARP_ATTR_SIZE];
    // Driver LUT values live in the -256..=255 range; the vendor scale
    // clamps anything outside it, so identity at value 0 needs in-range
    // samples.
    let samples: [i16; 6] = [-256, -1, 0, 100, 255, 127];
    for (index, sample) in samples.iter().enumerate() {
        let at = SHARP_MF_LUT_OFFSET + index * 2;
        base[at..at + 2].copy_from_slice(&sample.to_le_bytes());
    }
    state.sharp_attr = Some(base.clone());
    set_effect(&mut state, &mut port, IspEffect::Sharpness, 0).expect("sharp 0");
    assert!(port.read_log.is_empty(), "cached attr must not be re-read");
    let written = port.last_write(AK_ISP_SET_SHARP).expect("sharp write");
    assert_eq!(written, base.as_slice());
}

#[test]
fn test_set_sharp_scales_luts_and_clamps() {
    let mut state = ControlState::new();
    let mut port = FakeControlPort::default();
    let mut base = vec![0u8; SHARP_ATTR_SIZE];
    // Manual MF[0]=100, MF[1]=-300; manual HF[0]=255; linkage[0] MF[0]=64.
    base[SHARP_MF_LUT_OFFSET..SHARP_MF_LUT_OFFSET + 2].copy_from_slice(&100i16.to_le_bytes());
    base[SHARP_MF_LUT_OFFSET + 2..SHARP_MF_LUT_OFFSET + 4]
        .copy_from_slice(&(-300i16).to_le_bytes());
    base[SHARP_HF_LUT_OFFSET..SHARP_HF_LUT_OFFSET + 2].copy_from_slice(&255i16.to_le_bytes());
    let linkage_mf = SHARP_LINKAGE_BASE + SHARP_MF_LUT_IN_STRUCT;
    base[linkage_mf..linkage_mf + 2].copy_from_slice(&64i16.to_le_bytes());
    state.sharp_attr = Some(base.clone());
    // value 25 -> coeff = 75*1024/50 = 1536.
    set_effect(&mut state, &mut port, IspEffect::Sharpness, 25).expect("sharp 25");
    let written = port.last_write(AK_ISP_SET_SHARP).expect("sharp write");
    assert_eq!(i16_at(written, SHARP_MF_LUT_OFFSET), 150);
    assert_eq!(i16_at(written, SHARP_MF_LUT_OFFSET + 2), -256);
    assert_eq!(i16_at(written, SHARP_HF_LUT_OFFSET), 255);
    assert_eq!(i16_at(written, linkage_mf), 96);
    // The cache keeps the unscaled base so the next call blends from it.
    assert_eq!(state.sharp_attr.as_ref().expect("cache"), base.as_slice());
}

#[test]
fn test_set_sharp_fetches_cache_once() {
    let mut state = ControlState::new();
    let mut port = FakeControlPort::default();
    port.reads
        .insert(AK_ISP_GET_SHARP, vec![0u8; SHARP_ATTR_SIZE]);
    set_effect(&mut state, &mut port, IspEffect::Sharpness, 10).expect("sharp first");
    set_effect(&mut state, &mut port, IspEffect::Sharpness, -10).expect("sharp second");
    assert_eq!(port.read_log, vec![AK_ISP_GET_SHARP]);
    assert_eq!(port.writes_for(AK_ISP_SET_SHARP).len(), 2);
}

#[test]
fn test_set_sharp_read_failure_keeps_cache_empty() {
    let mut state = ControlState::new();
    let mut port = FakeControlPort {
        fail_read: Some(AK_ISP_GET_SHARP),
        ..Default::default()
    };
    let result = set_effect(&mut state, &mut port, IspEffect::Sharpness, 0);
    assert!(matches!(
        result,
        Err(IspError::Ioctl {
            operation: "AK_ISP_GET_SHARP",
            ..
        })
    ));
    assert!(state.sharp_attr.is_none());
    assert!(port.writes.is_empty());
}

#[test]
fn test_set_wdr_zero_is_identity() {
    let mut state = ControlState::new();
    let mut port = FakeControlPort::default();
    let mut base = vec![0u8; WDR_ATTR_SIZE];
    for index in 0..65u16 {
        let value = index * 7 % 1024;
        let at = WDR_MANUAL_TB_BASE + usize::from(index) * 2;
        base[at..at + 2].copy_from_slice(&value.to_le_bytes());
    }
    state.wdr_attr = Some(base.clone());
    set_effect(&mut state, &mut port, IspEffect::Wdr, 0).expect("wdr 0");
    let written = port.last_write(AK_ISP_SET_WDR).expect("wdr write");
    assert_eq!(written, base.as_slice());
}

#[test]
fn test_set_wdr_blends_with_default_para() {
    let mut state = ControlState::new();
    let mut port = FakeControlPort::default();
    let mut base = vec![0u8; WDR_ATTR_SIZE];
    base[WDR_MANUAL_TB_BASE..WDR_MANUAL_TB_BASE + 2].copy_from_slice(&512u16.to_le_bytes());
    base[WDR_MANUAL_TB_BASE + 128..WDR_MANUAL_TB_BASE + 130]
        .copy_from_slice(&1023u16.to_le_bytes());
    let linkage_tb1 = WDR_LINKAGE_BASE + WDR_TB_BASE_IN_STRUCT;
    base[linkage_tb1..linkage_tb1 + 2].copy_from_slice(&256u16.to_le_bytes());
    state.wdr_attr = Some(base);
    // value 50 -> coeff 2048: (area*2048 + para*(1024-2048)) >> 10.
    set_effect(&mut state, &mut port, IspEffect::Wdr, 50).expect("wdr 50");
    let written = port.last_write(AK_ISP_SET_WDR).expect("wdr write");
    // manual tb1[0]: (512*2048)>>10 = 1024 -> clamped to 1023.
    assert_eq!(u16_at(written, WDR_MANUAL_TB_BASE), 1023);
    // manual tb1[64]: para 1023 cancels the boost -> 1023.
    assert_eq!(u16_at(written, WDR_MANUAL_TB_BASE + 128), 1023);
    // linkage[0] tb1[0]: (256*2048)>>10 = 512.
    assert_eq!(u16_at(written, linkage_tb1), 512);
}

#[test]
fn test_set_wdr_wraps_like_u16_before_clamping() {
    let mut state = ControlState::new();
    let mut port = FakeControlPort::default();
    let mut base = vec![0u8; WDR_ATTR_SIZE];
    // 32769*2048 >> 10 = 65538; C assigns that to T_U16 (wraps to 2), so
    // the >1023 clamp never fires. The port must reproduce the wrap.
    base[WDR_MANUAL_TB_BASE..WDR_MANUAL_TB_BASE + 2].copy_from_slice(&32769u16.to_le_bytes());
    state.wdr_attr = Some(base);
    set_effect(&mut state, &mut port, IspEffect::Wdr, 50).expect("wdr wrap");
    let written = port.last_write(AK_ISP_SET_WDR).expect("wdr write");
    assert_eq!(u16_at(written, WDR_MANUAL_TB_BASE), 2);
}

#[test]
fn test_switch_mode_applies_subfile_skips_misc_and_reapplies_effects() {
    let cfg = mode_cfg(0xAA, 0x11);
    let mut state = ControlState::new();
    state.effects.hue = 10;
    state.effects.brightness = 5;
    let mut port = FakeControlPort::default();
    port.reads
        .insert(AK_ISP_GET_YUV_EFFECT, effect_buffer(0, 200));
    port.reads.insert(AK_ISP_GET_AE, ae_buffer(40, 1200, 0));
    port.reads
        .insert(AK_ISP_GET_SHARP, vec![0u8; SHARP_ATTR_SIZE]);
    port.reads
        .insert(AK_ISP_GET_FRAME_RATE, valid_frame_rate(10));
    switch_mode(&mut state, &mut port, &cfg, true).expect("switch to night");
    // MISC (module 21) must not be re-applied on a mode switch.
    assert!(
        !port
            .writes
            .iter()
            .any(|(command, _)| *command == AK_ISP_SET_MISC_ATTR)
    );
    // The night subfile's module data reached the hardware.
    let bb = port.last_write(AK_ISP_VP_SET_BLC).expect("night BB");
    assert_eq!(bb[4], 0x11);
    // Effect re-application follows the module writes in vendor order: hue
    // (EFFECT), brightness (AE), saturation (EFFECT), contrast (EFFECT),
    // sharp (SHARP). The mode switch then sets the sensor to the new
    // profile's high FPS. The WDR effect is deliberately not re-applied.
    let commands: Vec<u32> = port.writes.iter().map(|(command, _)| *command).collect();
    assert_eq!(
        &commands[commands.len() - 6..commands.len() - 1],
        &[
            AK_ISP_SET_YUV_EFFECT,
            AK_ISP_SET_AE,
            AK_ISP_SET_YUV_EFFECT,
            AK_ISP_SET_YUV_EFFECT,
            AK_ISP_SET_SHARP,
        ][..]
    );
    assert_eq!(commands.last(), Some(&AK_ISP_SET_SENSOR_FPS));
    assert_eq!(
        port.last_write(AK_ISP_SET_SENSOR_FPS).expect("fps write"),
        10i32.to_le_bytes()
    );
    // The vendor zeroes the saved offsets before re-applying, so hue adds
    // its +10 delta on top of the fake's uv_b=200 base: 200+10 = 210. The
    // first YUV write is module 15's raw subfile attr; the re-applied hue
    // effect is the second. Module writes go through write_module and do
    // not feed the fake's canned ioctl reads, so the re-application sees
    // the canned uv_b=200 base rather than the night profile's raw attr.
    let yuv_writes = port.writes_for(AK_ISP_SET_YUV_EFFECT);
    assert_eq!(i16_at(yuv_writes[1], 6), 210);
}

#[test]
fn test_switch_mode_selects_day_or_night_subfile() {
    let cfg = mode_cfg(0xAA, 0x11);
    let mut night_state = ControlState::new();
    let mut night_port = FakeControlPort::default();
    night_port
        .reads
        .insert(AK_ISP_GET_YUV_EFFECT, effect_buffer(0, 0));
    night_port.reads.insert(AK_ISP_GET_AE, ae_buffer(0, 0, 0));
    night_port
        .reads
        .insert(AK_ISP_GET_SHARP, vec![0u8; SHARP_ATTR_SIZE]);
    night_port
        .reads
        .insert(AK_ISP_GET_FRAME_RATE, valid_frame_rate(10));
    switch_mode(&mut night_state, &mut night_port, &cfg, true).expect("night");
    let mut day_state = ControlState::new();
    let mut day_port = FakeControlPort::default();
    day_port
        .reads
        .insert(AK_ISP_GET_YUV_EFFECT, effect_buffer(0, 0));
    day_port.reads.insert(AK_ISP_GET_AE, ae_buffer(0, 0, 0));
    day_port
        .reads
        .insert(AK_ISP_GET_SHARP, vec![0u8; SHARP_ATTR_SIZE]);
    day_port
        .reads
        .insert(AK_ISP_GET_FRAME_RATE, valid_frame_rate(15));
    switch_mode(&mut day_state, &mut day_port, &cfg, false).expect("day");
    assert_eq!(
        night_port.last_write(AK_ISP_VP_SET_BLC).expect("night BB")[4],
        0x11
    );
    assert_eq!(
        day_port.last_write(AK_ISP_VP_SET_BLC).expect("day BB")[4],
        0xAA
    );
    assert_eq!(
        night_port
            .last_write(AK_ISP_SET_SENSOR_FPS)
            .expect("night fps"),
        10i32.to_le_bytes()
    );
    assert_eq!(
        day_port.last_write(AK_ISP_SET_SENSOR_FPS).expect("day fps"),
        15i32.to_le_bytes()
    );
}

#[test]
fn test_switch_mode_replaces_sharp_and_wdr_caches() {
    let cfg = mode_cfg(0xAA, 0x11);
    let mut state = ControlState::new();
    state.sharp_attr = Some(vec![0x55; SHARP_ATTR_SIZE]);
    state.wdr_attr = Some(vec![0x55; WDR_ATTR_SIZE]);
    let mut port = FakeControlPort::default();
    port.reads
        .insert(AK_ISP_GET_YUV_EFFECT, effect_buffer(0, 0));
    port.reads.insert(AK_ISP_GET_AE, ae_buffer(0, 0, 0));
    port.reads
        .insert(AK_ISP_GET_FRAME_RATE, valid_frame_rate(10));
    switch_mode(&mut state, &mut port, &cfg, true).expect("switch");
    // The night subfile's module payloads replaced the caches (the attr body
    // is the normalized module payload after the 4-byte module header).
    let sharp = state.sharp_attr.as_ref().expect("sharp cache");
    assert!(sharp.iter().all(|byte| *byte == 0x11));
    assert_eq!(
        state.wdr_attr, None,
        "fixture has no WDR module; cache stays empty"
    );
    // A sharp effect call now blends from the cached night attr without a GET.
    let reads_before = port.read_log.len();
    set_effect(&mut state, &mut port, IspEffect::Sharpness, 0).expect("sharp");
    assert_eq!(port.read_log.len(), reads_before);
}

#[test]
fn test_switch_mode_rejects_missing_subfile() {
    let cfg = SensorCfg::from_parts(
        PathBuf::from("/test/isp_day_only.conf"),
        0x1084,
        0,
        vec![(
            DAY_SUBFILE_ID,
            DayConfig {
                version: 4,
                modules: vec![],
                sensor_regs: vec![],
            },
        )],
    );
    let mut state = ControlState::new();
    let mut port = FakeControlPort::default();
    let result = switch_mode(&mut state, &mut port, &cfg, true);
    assert!(matches!(
        result,
        Err(IspError::MissingSubfile { subfile_id: 1 })
    ));
    assert!(port.writes.is_empty());
}

#[test]
fn test_set_power_hz_recomputes_exposure_step() {
    let mut state = ControlState::new();
    let mut port = FakeControlPort::default();
    port.reads
        .insert(AK_ISP_GET_SENSOR_FPS, 25i32.to_le_bytes().to_vec());
    port.reads.insert(AK_ISP_GET_AE, ae_buffer(40, 1200, 999));
    set_power_hz(&mut state, &mut port, 60).expect("60Hz");
    assert_eq!(state.power_hz, 60);
    // exp_step = 1200*25/120 = 250.
    let written = port.last_write(AK_ISP_SET_AE).expect("ae write");
    assert_eq!(
        u32::from_le_bytes(written[32..36].try_into().expect("4 bytes")),
        250
    );
    set_power_hz(&mut state, &mut port, 50).expect("50Hz");
    // exp_step = 1200*25/100 = 300.
    let written = port.last_write(AK_ISP_SET_AE).expect("ae write 2");
    assert_eq!(
        u32::from_le_bytes(written[32..36].try_into().expect("4 bytes")),
        300
    );
    // 12/13 fps sensors use the 125-based special case.
    port.reads
        .insert(AK_ISP_GET_SENSOR_FPS, 12i32.to_le_bytes().to_vec());
    set_power_hz(&mut state, &mut port, 60).expect("60Hz @12fps");
    let written = port.last_write(AK_ISP_SET_AE).expect("ae write 3");
    assert_eq!(
        u32::from_le_bytes(written[32..36].try_into().expect("4 bytes")),
        125
    );
}

#[test]
fn test_set_power_hz_keeps_step_when_anti_flicker_step_is_one() {
    let mut state = ControlState::new();
    state.anti_flicker.default_exp_step = 1;
    let mut port = FakeControlPort::default();
    port.reads
        .insert(AK_ISP_GET_SENSOR_FPS, 25i32.to_le_bytes().to_vec());
    port.reads.insert(AK_ISP_GET_AE, ae_buffer(40, 1200, 999));
    set_power_hz(&mut state, &mut port, 60).expect("60Hz");
    // default_exp_step == 1 suppresses the recompute; the read value passes
    // through unchanged (force_flag is never set by SDK-reachable paths).
    let written = port.last_write(AK_ISP_SET_AE).expect("ae write");
    assert_eq!(
        u32::from_le_bytes(written[32..36].try_into().expect("4 bytes")),
        999
    );
}

#[test]
fn test_set_power_hz_rejects_other_frequencies() {
    let mut state = ControlState::new();
    let mut port = FakeControlPort::default();
    for hz in [0i32, 49, 61, 100] {
        assert!(matches!(
            set_power_hz(&mut state, &mut port, hz),
            Err(IspError::ControlRejected(_))
        ));
    }
    assert!(port.read_log.is_empty());
    assert!(port.writes.is_empty());
}

#[test]
fn test_switch_mode_invalidates_cached_blc_profile() {
    let cfg = mode_cfg(0xAA, 0x11);
    let mut state = ControlState::new();
    state.blc_manual = true;
    state.blc_profile = Some(IspBlcAttr {
        blc_mode: 1,
        m_blc: IspBlc {
            bl_r_offset: 13,
            ..Default::default()
        },
        ..Default::default()
    });
    let night_profile = IspBlcAttr {
        blc_mode: 1,
        m_blc: IspBlc {
            bl_r_offset: 21,
            ..Default::default()
        },
        ..Default::default()
    };
    let mut port = FakeControlPort::default();
    port.reads
        .insert(AK_ISP_GET_YUV_EFFECT, effect_buffer(0, 0));
    port.reads.insert(AK_ISP_GET_AE, ae_buffer(0, 0, 0));
    port.reads
        .insert(AK_ISP_GET_SHARP, vec![0u8; SHARP_ATTR_SIZE]);
    port.reads
        .insert(AK_ISP_GET_FRAME_RATE, valid_frame_rate(10));
    port.reads
        .insert(AK_ISP_VP_GET_BLC, attr_to_bytes(&night_profile));
    switch_mode(&mut state, &mut port, &cfg, true).expect("switch to night");
    assert!(!state.blc_manual);
    assert!(state.blc_profile.is_none());
    let writes_before = port.writes_for(AK_ISP_VP_SET_BLC).len();
    set_blc(&mut state, &mut port, 0).expect("blc 0");
    assert_eq!(
        state.blc_profile.as_ref().expect("night profile"),
        &night_profile
    );
    assert_eq!(
        port.writes_for(AK_ISP_VP_SET_BLC).len(),
        writes_before,
        "level 0 must reuse the newly cached profile without writing"
    );
}

#[test]
fn test_set_blc_profile_restore_sequence() {
    let mut state = ControlState::new();
    let mut port = FakeControlPort::default();
    let profile = IspBlcAttr {
        blc_mode: 1,
        m_blc: IspBlc {
            black_level_enable: 7,
            bl_r_offset: 13,
            ..Default::default()
        },
        ..Default::default()
    };
    port.reads
        .insert(AK_ISP_VP_GET_BLC, attr_to_bytes(&profile));
    // Out-of-range levels are rejected before any ioctl.
    for level in [-1i32, 101] {
        assert!(matches!(
            set_blc(&mut state, &mut port, level),
            Err(IspError::ControlRejected(_))
        ));
    }
    assert!(port.read_log.is_empty());
    // Level 0 with the profile still in force: cache it, write nothing.
    set_blc(&mut state, &mut port, 0).expect("blc 0");
    assert!(port.writes.is_empty());
    assert!(!state.blc_manual);
    assert_eq!(state.blc_profile.as_ref().expect("profile"), &profile);
    // Level 10: manual write with offset = 10*512/50 = 102.
    set_blc(&mut state, &mut port, 10).expect("blc 10");
    assert!(state.blc_manual);
    let written = port.last_write(AK_ISP_VP_SET_BLC).expect("blc write");
    let written = attr_from_bytes::<IspBlcAttr>(written).expect("written attr");
    assert_eq!(written.blc_mode, 0);
    assert_eq!(written.m_blc.black_level_enable, 1);
    assert_eq!(written.m_blc.bl_r_offset, 102);
    assert_eq!(written.m_blc.bl_b_offset, 102);
    // Level 0 again: restore the pristine profile and clear the flag.
    set_blc(&mut state, &mut port, 0).expect("blc restore");
    assert!(!state.blc_manual);
    let written = port
        .last_write(AK_ISP_VP_SET_BLC)
        .expect("blc restore write");
    let written = attr_from_bytes::<IspBlcAttr>(written).expect("restored attr");
    assert_eq!(written, profile);
}

#[test]
fn test_set_blc_write_failure_keeps_manual_flag() {
    let mut state = ControlState::new();
    let mut port = FakeControlPort {
        fail_write: Some(AK_ISP_VP_SET_BLC),
        ..Default::default()
    };
    port.reads.insert(AK_ISP_VP_GET_BLC, vec![0u8; 182]);
    let result = set_blc(&mut state, &mut port, 10);
    assert!(matches!(
        result,
        Err(IspError::Ioctl {
            operation: "AK_ISP_VP_SET_BLC",
            ..
        })
    ));
    assert!(
        !state.blc_manual,
        "manual flag flips only after a successful write"
    );
}

#[test]
fn test_get_blc_returns_raw_attr() {
    let mut port = FakeControlPort::default();
    let mut raw = vec![0xA5u8; 182];
    raw[0] = 0x01;
    port.reads.insert(AK_ISP_VP_GET_BLC, raw.clone());
    assert_eq!(get_blc(&mut port).expect("blc"), raw);
}

#[test]
fn test_set_wb_type_accepts_only_manual_and_auto() {
    let mut port = FakeControlPort::default();
    set_wb_type(&mut port, 0).expect("manual");
    set_wb_type(&mut port, 1).expect("auto");
    assert!(matches!(
        set_wb_type(&mut port, 2),
        Err(IspError::ControlRejected(_))
    ));
    let writes = port.writes_for(AK_ISP_SET_WB_TYPE);
    assert_eq!(writes.len(), 2);
    assert_eq!(writes[0], &[0u8, 0]);
    assert_eq!(writes[1], &[1u8, 0]);
}

#[test]
fn test_set_mwb_gains_preserves_other_fields() {
    let mut port = FakeControlPort::default();
    let attr = IspMwbAttr {
        r_gain: 1,
        g_gain: 512,
        b_gain: 2,
        r_offset: 3,
        g_offset: 4,
        b_offset: 5,
    };
    port.reads.insert(AK_ISP_GET_MWB, attr_to_bytes(&attr));
    set_mwb_gains(&mut port, 100, 200).expect("mwb");
    let written = port.last_write(AK_ISP_SET_MWB).expect("mwb write");
    let written = attr_from_bytes::<IspMwbAttr>(written).expect("attr");
    assert_eq!(written.r_gain, 100);
    assert_eq!(written.g_gain, 512);
    assert_eq!(written.b_gain, 200);
    assert_eq!(
        (written.r_offset, written.g_offset, written.b_offset),
        (3, 4, 5)
    );
}

#[test]
fn test_get_mwb_returns_raw_attr() {
    let mut port = FakeControlPort::default();
    port.reads.insert(AK_ISP_GET_MWB, vec![0x5Au8; 12]);
    assert_eq!(get_mwb(&mut port).expect("mwb"), vec![0x5Au8; 12]);
}

#[test]
fn test_ae_luma_returns_avg_lumi_byte() {
    let mut port = FakeControlPort::default();
    port.reads
        .insert(AK_ISP_GET_AE_RUN_INFO, run_info_buffer(77, 0, 0, 0, 0));
    assert_eq!(ae_luma(&mut port).expect("luma"), 77);
}

#[test]
fn test_ae_attr_rejects_unpopulated_attrs() {
    let mut port = FakeControlPort::default();
    let zeroed = IspAeAttr::default();
    port.reads.insert(AK_ISP_GET_AE, attr_to_bytes(&zeroed));
    assert!(matches!(
        ae_attr(&mut port),
        Err(IspError::ControlRejected(_))
    ));
    let loaded = IspAeAttr {
        a_gain_max: 24,
        target_lumiance: 42,
        ..Default::default()
    };
    let raw = attr_to_bytes(&loaded);
    port.reads.insert(AK_ISP_GET_AE, raw.clone());
    assert_eq!(ae_attr(&mut port).expect("ae attr"), raw);
}

#[test]
fn test_awb_stat_extracts_total_cnt() {
    let mut port = FakeControlPort::default();
    let mut raw = vec![0u8; 196];
    for index in 0..10u32 {
        let at = 120 + index as usize * 4;
        raw[at..at + 4].copy_from_slice(&(index * 1000 + 7).to_le_bytes());
    }
    port.reads.insert(AK_ISP_GET_AWB_STAT_INFO, raw);
    assert_eq!(
        awb_stat(&mut port).expect("awb"),
        [7, 1007, 2007, 3007, 4007, 5007, 6007, 7007, 8007, 9007]
    );
}

#[test]
fn test_ae_run_info_returns_raw_bytes() {
    let mut port = FakeControlPort::default();
    let raw = run_info_buffer(30, 256, 512, 128, 100);
    port.reads.insert(AK_ISP_GET_AE_RUN_INFO, raw.clone());
    assert_eq!(ae_run_info(&mut port).expect("run info"), raw);
}

#[test]
fn test_lum_factor_matches_daemon_computation() {
    let mut port = FakeControlPort::default();
    let fps = IspFrameRateAttr {
        hight_light_frame_rate: 25,
        hight_light_max_exp_time: 100,
        low_light_frame_rate: 12,
        low_light_max_exp_time: 200,
        ..Default::default()
    };
    port.reads
        .insert(AK_ISP_GET_FRAME_RATE, attr_to_bytes(&fps));
    port.reads
        .insert(AK_ISP_GET_SENSOR_FPS, 25i32.to_le_bytes().to_vec());
    // a*d>>8 = 256; *isp>>8 = 256; *exp(10) = 2560; /high_exp(100) = 25 raw.
    // avg_lumi 51 -> 25*40/51 = 19.
    port.reads.insert(
        AK_ISP_GET_AE_RUN_INFO,
        run_info_buffer(51, 256, 256, 256, 10),
    );
    assert_eq!(lum_factor(&mut port).expect("lum factor"), 19);
    // Zero avg_lumi substitutes the 40 setpoint: 25*40/40 = 25.
    port.reads.insert(
        AK_ISP_GET_AE_RUN_INFO,
        run_info_buffer(0, 256, 256, 256, 10),
    );
    assert_eq!(lum_factor(&mut port).expect("lum factor zero avg"), 25);
    // Low-fps branch: 2560/200 = 12 raw; avg 51 -> 12*40/51 = 9.
    port.reads
        .insert(AK_ISP_GET_SENSOR_FPS, 12i32.to_le_bytes().to_vec());
    port.reads.insert(
        AK_ISP_GET_AE_RUN_INFO,
        run_info_buffer(51, 256, 256, 256, 10),
    );
    assert_eq!(lum_factor(&mut port).expect("lum factor low"), 9);
}

#[test]
fn test_lum_factor_rejects_unavailable_readings() {
    let mut port = FakeControlPort::default();
    port.reads.insert(
        AK_ISP_GET_FRAME_RATE,
        attr_to_bytes(&IspFrameRateAttr {
            hight_light_frame_rate: 25,
            hight_light_max_exp_time: 0,
            ..Default::default()
        }),
    );
    assert!(matches!(
        lum_factor(&mut port),
        Err(IspError::ControlRejected(_))
    ));
    // A sensor fps matching neither configured level has no exposure time.
    // The vendor reads the AE stat info before the fps check, so the canned
    // run-info read must succeed for the rejection to be the fps one.
    port.reads.insert(
        AK_ISP_GET_FRAME_RATE,
        attr_to_bytes(&IspFrameRateAttr {
            hight_light_frame_rate: 25,
            hight_light_max_exp_time: 100,
            ..Default::default()
        }),
    );
    port.reads
        .insert(AK_ISP_GET_SENSOR_FPS, 30i32.to_le_bytes().to_vec());
    port.reads.insert(
        AK_ISP_GET_AE_RUN_INFO,
        run_info_buffer(51, 256, 256, 256, 10),
    );
    assert!(matches!(
        lum_factor(&mut port),
        Err(IspError::ControlRejected(_))
    ));
}

#[test]
fn test_write_style_id_writes_one_byte() {
    let path = std::env::temp_dir().join("anyka-styleid-control-test.bin");
    write_style_id_at(&path, 42).expect("style id write");
    assert_eq!(std::fs::read(&path).expect("read back"), vec![42u8]);
    assert!(matches!(
        write_style_id(256),
        Err(IspError::ControlRejected(_))
    ));
    assert!(matches!(
        write_style_id(-1),
        Err(IspError::ControlRejected(_))
    ));
}

#[test]
fn test_note_module_caches_attrs_and_anti_flicker() {
    let mut state = ControlState::new();
    // SHARP/WDR caches come from the module payload after the 4-byte header.
    let mut sharp = vec![0x33u8; 4 + SHARP_ATTR_SIZE];
    sharp[0..2].copy_from_slice(&11u16.to_le_bytes());
    note_module(&mut state, 11, sharp.len(), &sharp);
    let cache = state.sharp_attr.as_ref().expect("sharp cache").clone();
    assert_eq!(cache.len(), SHARP_ATTR_SIZE);
    assert!(cache.iter().all(|byte| *byte == 0x33));
    // A v3 module shorter than header+attr must not disturb the cache.
    note_module(&mut state, 11, 100, &vec![0u8; 4 + SHARP_ATTR_SIZE]);
    let cache = state.sharp_attr.as_ref().expect("sharp cache").clone();
    assert!(cache.iter().all(|byte| *byte == 0x33));
    // EXP module: the anti-flicker cache tracks exp_time_min/exp_step of the
    // AE attr at module payload offset 36 (exp_time_min +4, exp_step +32).
    let mut exp = vec![0u8; 240];
    exp[0..2].copy_from_slice(&20u16.to_le_bytes());
    exp[36 + 4..36 + 8].copy_from_slice(&55u32.to_le_bytes());
    exp[36 + 32..36 + 36].copy_from_slice(&7u32.to_le_bytes());
    note_module(&mut state, 20, exp.len(), &exp);
    assert_eq!(state.anti_flicker.default_exp_time_min, 55);
    assert_eq!(state.anti_flicker.default_exp_step, 7);
    clear_anti_flicker(&mut state);
    assert_eq!(state.anti_flicker.default_exp_step, 0);
    assert_eq!(state.anti_flicker.default_exp_time_min, 0);
}
