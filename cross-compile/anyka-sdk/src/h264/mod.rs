// SPDX-License-Identifier: GPL-3.0-or-later
//! H.264 Annex B headers for the Hantro 8290 encoder.
//!
//! Ported from OpenIPC/linux `drivers/media/platform/anyka/ak-venc-h264.c`,
//! copyright (C) 2026 Alex Zhang, GPL-2.0-or-later.

use thiserror::Error;

pub mod gop;
pub mod job;
pub mod rc;
pub mod registers;

pub const NAL_SPS: u8 = 7;
pub const NAL_PPS: u8 = 8;

const RBSP_MAX: usize = 128;
const MAX_MBS: u64 = 1024;

/// Rotation the Hantro preprocessor applies to the input picture.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Rotation {
    #[default]
    None,
    Clockwise90,
    Clockwise270,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum H264Error {
    #[error("invalid picture geometry")]
    InvalidGeometry,
    #[error("unsupported H.264 syntax for the 8290")]
    UnsupportedSyntax,
    #[error("output buffer too small")]
    BufferTooSmall,
    #[error("bitstream writer overflow")]
    BitstreamOverflow,
}

/// MSB-first bit writer with the same bounds and overflow behaviour as the
/// C reference. The buffer is zeroed on construction.
pub struct BitWriter<'a> {
    buf: &'a mut [u8],
    bit: usize,
    overflow: bool,
}

impl<'a> BitWriter<'a> {
    pub fn new(buf: &'a mut [u8]) -> Self {
        buf.fill(0);
        Self {
            buf,
            bit: 0,
            overflow: false,
        }
    }

    pub fn put(&mut self, bits: u8, value: u32) {
        if self.overflow {
            return;
        }
        if bits == 0 || bits > 32 {
            self.overflow = true;
            return;
        }
        if self.bit.saturating_add(bits as usize) > self.buf.len().saturating_mul(8) {
            self.overflow = true;
            return;
        }
        for i in 0..bits {
            let src = bits - 1 - i;
            if (value >> src) & 1 != 0 {
                self.buf[self.bit >> 3] |= 0x80u8 >> (self.bit & 7);
            }
            self.bit += 1;
        }
    }

    pub fn put1(&mut self, flag: bool) {
        self.put(1, u32::from(flag));
    }

    pub fn ue(&mut self, value: u32) {
        if self.overflow {
            return;
        }
        if value == u32::MAX {
            self.overflow = true;
            return;
        }
        let v = value + 1;
        let mut leading = 0u32;
        while leading < 31 && (v >> (leading + 1)) != 0 {
            leading += 1;
        }
        if leading > 0 {
            self.put(leading as u8, 0);
        }
        self.put((leading + 1) as u8, v);
    }

    pub fn se(&mut self, value: i32) {
        let code = if value > 0 {
            ((value as u32) << 1) - 1
        } else {
            let magnitude = -(value as i64) as u64;
            let coded = magnitude << 1;
            if coded > u32::MAX as u64 {
                self.overflow = true;
                return;
            }
            coded as u32
        };
        self.ue(code);
    }

    pub fn rbsp_trailing(&mut self) {
        self.put1(true);
        // After an overflow `put1` no longer advances `bit`.
        while !self.overflow && self.bit & 7 != 0 {
            self.put1(false);
        }
    }

    /// Byte length of the written RBSP, or zero after an overflow.
    pub fn len(&self) -> usize {
        if self.overflow {
            0
        } else {
            (self.bit + 7) >> 3
        }
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn overflowed(&self) -> bool {
        self.overflow
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Vui {
    pub time_scale: u32,
    pub num_units_in_tick: u32,
    pub fixed_frame_rate: bool,
    pub sar_width: u32,
    pub sar_height: u32,
    pub video_full_range: bool,
    pub pic_struct_present: bool,
    pub bitstream_restriction: bool,
    pub max_dec_frame_buffering: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Sps {
    pub profile_idc: u32,
    pub level_idc: u32,
    pub constraint_set0: bool,
    pub constraint_set1: bool,
    pub constraint_set2: bool,
    pub constraint_set3: bool,
    pub sps_id: u32,
    pub log2_max_frame_num_minus4: u32,
    pub pic_order_cnt_type: u32,
    pub num_ref_frames: u32,
    pub gaps_in_frame_num_allowed: bool,
    pub width_mbs_minus1: u32,
    pub height_map_units_minus1: u32,
    pub frame_mbs_only: bool,
    pub direct_8x8_inference: bool,
    pub crop: bool,
    pub crop_left: u32,
    pub crop_right: u32,
    pub crop_top: u32,
    pub crop_bottom: u32,
    pub vui: Vui,
}

impl Default for Sps {
    fn default() -> Self {
        let mut sps = Self {
            profile_idc: 66,
            level_idc: 30,
            constraint_set0: true,
            constraint_set1: true,
            constraint_set2: true,
            constraint_set3: false,
            sps_id: 0,
            log2_max_frame_num_minus4: 12,
            pic_order_cnt_type: 2,
            num_ref_frames: 1,
            gaps_in_frame_num_allowed: false,
            width_mbs_minus1: 10,
            height_map_units_minus1: 8,
            frame_mbs_only: true,
            direct_8x8_inference: true,
            crop: false,
            crop_left: 0,
            crop_right: 0,
            crop_top: 0,
            crop_bottom: 0,
            vui: Vui::default(),
        };
        sps.vui.bitstream_restriction = true;
        sps.vui.max_dec_frame_buffering = sps.num_ref_frames;
        sps
    }
}

impl Sps {
    pub fn set_geometry(
        &mut self,
        width: u32,
        height: u32,
        rotation: Rotation,
    ) -> Result<(), H264Error> {
        if width == 0 || height == 0 || width & 1 != 0 || height & 1 != 0 {
            return Err(H264Error::InvalidGeometry);
        }
        let mbw = u64::from(width).div_ceil(16);
        let mbh = u64::from(height).div_ceil(16);
        if mbw > MAX_MBS || mbh > MAX_MBS {
            return Err(H264Error::InvalidGeometry);
        }
        self.width_mbs_minus1 = (mbw - 1) as u32;
        self.height_map_units_minus1 = (mbh - 1) as u32;
        let pad_w = (mbw * 16 - u64::from(width)) / 2;
        let pad_h = (mbh * 16 - u64::from(height)) / 2;
        self.crop_left = 0;
        self.crop_right = 0;
        self.crop_top = 0;
        self.crop_bottom = 0;
        match rotation {
            Rotation::Clockwise90 => {
                self.crop_left = pad_w as u32;
                self.crop_bottom = pad_h as u32;
            }
            Rotation::Clockwise270 => {
                self.crop_right = pad_w as u32;
                self.crop_top = pad_h as u32;
            }
            Rotation::None => {
                self.crop_right = pad_w as u32;
                self.crop_bottom = pad_h as u32;
            }
        }
        self.crop = self.crop_left != 0
            || self.crop_right != 0
            || self.crop_top != 0
            || self.crop_bottom != 0;
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Pps {
    pub pps_id: u32,
    pub sps_id: u32,
    pub entropy_coding_mode: bool,
    pub pic_order_present: bool,
    pub num_slice_groups_minus1: u32,
    pub num_ref_idx_l0_minus1: u32,
    pub num_ref_idx_l1_minus1: u32,
    pub weighted_pred: bool,
    pub weighted_bipred_idc: u32,
    pub pic_init_qp_minus26: i32,
    pub pic_init_qs_minus26: i32,
    pub chroma_qp_index_offset: i32,
    pub deblocking_filter_control_present: bool,
    pub constrained_intra_pred: bool,
    pub redundant_pic_cnt_present: bool,
    pub transform_8x8: bool,
}

impl Default for Pps {
    fn default() -> Self {
        Self {
            pps_id: 0,
            sps_id: 0,
            entropy_coding_mode: false,
            pic_order_present: false,
            num_slice_groups_minus1: 0,
            num_ref_idx_l0_minus1: 0,
            num_ref_idx_l1_minus1: 0,
            weighted_pred: false,
            weighted_bipred_idc: 0,
            pic_init_qp_minus26: 0,
            pic_init_qs_minus26: 0,
            chroma_qp_index_offset: 0,
            deblocking_filter_control_present: true,
            constrained_intra_pred: false,
            redundant_pic_cnt_present: false,
            transform_8x8: false,
        }
    }
}

fn vui_present(vui: &Vui) -> bool {
    vui.time_scale != 0
        || vui.bitstream_restriction
        || vui.video_full_range
        || vui.sar_width != 0
        || vui.pic_struct_present
}

fn write_vui(writer: &mut BitWriter<'_>, vui: &Vui) {
    if vui.sar_width != 0 && vui.sar_height != 0 {
        writer.put1(true);
        if vui.sar_width == vui.sar_height {
            writer.put(8, 1);
        } else {
            writer.put(8, 255);
            writer.put(16, vui.sar_width);
            writer.put(16, vui.sar_height);
        }
    } else {
        writer.put1(false);
    }
    writer.put1(false); // overscan_info_present_flag
    if vui.video_full_range {
        writer.put1(true);
        writer.put(3, 5); // video_format: unspecified
        writer.put1(true); // video_full_range_flag
        writer.put1(false); // colour_description_present_flag
    } else {
        writer.put1(false);
    }
    writer.put1(false); // chroma_loc_info_present_flag
    if vui.time_scale != 0 {
        writer.put1(true);
        writer.put(32, vui.num_units_in_tick);
        writer.put(32, vui.time_scale);
        writer.put1(vui.fixed_frame_rate);
    } else {
        writer.put1(false);
    }
    writer.put1(false); // nal_hrd_parameters_present_flag
    writer.put1(false); // vcl_hrd_parameters_present_flag
    writer.put1(vui.pic_struct_present);
    writer.put1(vui.bitstream_restriction);
    if vui.bitstream_restriction {
        writer.put1(true); // motion_vectors_over_pic_boundaries_flag
        writer.ue(0); // max_bytes_per_pic_denom
        writer.ue(0); // max_bits_per_mb_denom
        writer.ue(9); // log2_max_mv_length_horizontal
        writer.ue(7); // log2_max_mv_length_vertical
        writer.ue(0); // num_reorder_frames
        writer.ue(vui.max_dec_frame_buffering);
    }
}

fn finish(writer: &BitWriter<'_>) -> Result<(), H264Error> {
    if writer.overflowed() {
        Err(H264Error::BitstreamOverflow)
    } else {
        Ok(())
    }
}

pub fn write_sps(writer: &mut BitWriter<'_>, sps: &Sps) -> Result<(), H264Error> {
    writer.put(8, sps.profile_idc);
    writer.put1(sps.constraint_set0);
    writer.put1(sps.constraint_set1);
    writer.put1(sps.constraint_set2);
    writer.put1(sps.constraint_set3);
    writer.put(4, 0);
    writer.put(8, sps.level_idc);
    writer.ue(sps.sps_id);
    if sps.profile_idc > 99 {
        writer.ue(1); // chroma_format_idc: 4:2:0
        writer.ue(0); // bit_depth_luma_minus8
        writer.ue(0); // bit_depth_chroma_minus8
        writer.put1(false); // qpprime_y_zero_transform_bypass_flag
        writer.put1(false); // seq_scaling_matrix_present_flag
    }
    writer.ue(sps.log2_max_frame_num_minus4);
    writer.ue(sps.pic_order_cnt_type);
    if sps.pic_order_cnt_type != 2 || !sps.frame_mbs_only {
        return Err(H264Error::UnsupportedSyntax);
    }
    writer.ue(sps.num_ref_frames);
    writer.put1(sps.gaps_in_frame_num_allowed);
    writer.ue(sps.width_mbs_minus1);
    writer.ue(sps.height_map_units_minus1);
    writer.put1(sps.frame_mbs_only);
    writer.put1(sps.direct_8x8_inference);
    writer.put1(sps.crop);
    if sps.crop {
        writer.ue(sps.crop_left);
        writer.ue(sps.crop_right);
        writer.ue(sps.crop_top);
        writer.ue(sps.crop_bottom);
    }
    let present = vui_present(&sps.vui);
    writer.put1(present);
    if present {
        write_vui(writer, &sps.vui);
    }
    writer.rbsp_trailing();
    finish(writer)
}

pub fn write_pps(writer: &mut BitWriter<'_>, pps: &Pps) -> Result<(), H264Error> {
    writer.ue(pps.pps_id);
    writer.ue(pps.sps_id);
    writer.put1(pps.entropy_coding_mode);
    writer.put1(pps.pic_order_present);
    writer.ue(pps.num_slice_groups_minus1);
    if pps.num_slice_groups_minus1 != 0 {
        return Err(H264Error::UnsupportedSyntax);
    }
    writer.ue(pps.num_ref_idx_l0_minus1);
    writer.ue(pps.num_ref_idx_l1_minus1);
    writer.put1(pps.weighted_pred);
    writer.put(2, pps.weighted_bipred_idc);
    writer.se(pps.pic_init_qp_minus26);
    writer.se(pps.pic_init_qs_minus26);
    writer.se(pps.chroma_qp_index_offset);
    writer.put1(pps.deblocking_filter_control_present);
    writer.put1(pps.constrained_intra_pred);
    writer.put1(pps.redundant_pic_cnt_present);
    if pps.transform_8x8 {
        writer.put1(true);
        writer.put1(false); // pic_scaling_matrix_present_flag
        writer.se(pps.chroma_qp_index_offset);
    }
    writer.rbsp_trailing();
    finish(writer)
}

pub fn escape_rbsp(rbsp: &[u8], out: &mut [u8]) -> Result<usize, H264Error> {
    let mut n = 0usize;
    let mut zeroes = 0u8;
    for &byte in rbsp {
        if zeroes >= 2 && byte <= 3 {
            if n >= out.len() {
                return Err(H264Error::BufferTooSmall);
            }
            out[n] = 0x03;
            n += 1;
            zeroes = 0;
        }
        if n >= out.len() {
            return Err(H264Error::BufferTooSmall);
        }
        out[n] = byte;
        n += 1;
        zeroes = if byte == 0 { zeroes + 1 } else { 0 };
    }
    Ok(n)
}

pub fn nal(out: &mut [u8], ref_idc: u8, nal_type: u8, rbsp: &[u8]) -> Result<usize, H264Error> {
    if rbsp.is_empty() {
        return Err(H264Error::UnsupportedSyntax);
    }
    if out.len() < 5 {
        return Err(H264Error::BufferTooSmall);
    }
    out[..4].copy_from_slice(&[0, 0, 0, 1]);
    out[4] = ((ref_idc & 3) << 5) | (nal_type & 0x1f);
    let n = escape_rbsp(rbsp, &mut out[5..])?;
    if n == 0 {
        return Err(H264Error::BufferTooSmall);
    }
    Ok(5 + n)
}

pub fn write_headers(out: &mut [u8], sps: &Sps, pps: &Pps) -> Result<usize, H264Error> {
    let mut sps_rbsp = [0u8; RBSP_MAX];
    let mut pps_rbsp = [0u8; RBSP_MAX];
    let mut writer = BitWriter::new(&mut sps_rbsp);
    write_sps(&mut writer, sps)?;
    let sps_len = writer.len();
    let mut writer = BitWriter::new(&mut pps_rbsp);
    write_pps(&mut writer, pps)?;
    let pps_len = writer.len();
    let sps_n = nal(out, 3, NAL_SPS, &sps_rbsp[..sps_len])?;
    let pps_n = nal(&mut out[sps_n..], 3, NAL_PPS, &pps_rbsp[..pps_len])?;
    Ok(sps_n + pps_n)
}

/// Trailing partial 64-bit word of a byte-aligned header, for the 8290 stream
/// header remainder registers. Returns `(bit_count, msb, lsb)`.
pub fn hdr_remainder(hdr: &[u8]) -> (u32, u32, u32) {
    let bits = (hdr.len() & 7) as u32 * 8;
    if bits == 0 {
        return (0, 0, 0);
    }
    let offset = hdr.len() & !7;
    let mut word = 0u64;
    for i in 0..8 {
        let byte = hdr.get(offset + i).copied().unwrap_or(0);
        word = (word << 8) | u64::from(byte);
    }
    (bits, (word >> 32) as u32, word as u32)
}

#[cfg(test)]
mod tests;
