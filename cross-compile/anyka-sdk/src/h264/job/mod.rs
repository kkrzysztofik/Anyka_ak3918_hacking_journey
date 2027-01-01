// SPDX-License-Identifier: GPL-3.0-or-later
//! Per-frame H.264 encoder session: GOP, rate control, headers, and the
//! Hantro 8290 register job.
//!
//! Ported from the H.264 path in OpenIPC/linux `ak-venc.c`, copyright (C)
//! 2026 Alex Zhang, GPL-2.0-or-later.

use thiserror::Error;

use super::gop::Gop;
use super::rc::{Rc, RcConfig, RcError, RcFrame, RcResult};
use super::registers::{
    self, FrameStores, H264Config, RegisterError, Registers, configure_h264, frames_bytes,
    input_apply, output_apply, output_bytes,
};
use super::{H264Error, Pps, Rotation, Sps, hdr_remainder, write_headers};

pub const HEADER_MAX: usize = 128;
const CABAC_BYTES: usize = 48_256;
const NAL_SPARE: u32 = 16;
const MIN_IDR_BUFFER: usize = 16;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum H264Profile {
    Baseline,
    #[default]
    ConstrainedBaseline,
}

/// Static video geometry and header parameters for one encoder.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EncoderConfig {
    pub width: u32,
    pub height: u32,
    /// Capture row stride in pixels, at least the picture width; 0 means the
    /// picture width.
    pub input_row_length: u32,
    pub rotation: Rotation,
    /// PPS pic_init_qp_minus26 is derived from this constant QP.
    pub pps_qp: u32,
    /// H.264 level times ten; 0 picks the lowest level from 3.0 up that fits
    /// the picture size, frame rate and bitrate. An explicit level that does
    /// not fit them is rejected.
    pub level_idc: u32,
    pub profile: H264Profile,
    /// Emit VUI timing from the rate-control frame rate.
    pub vui_frame_rate: bool,
}

impl Default for EncoderConfig {
    fn default() -> Self {
        Self {
            width: 1280,
            height: 720,
            input_row_length: 0,
            rotation: Rotation::None,
            pps_qp: 26,
            level_idc: 0,
            profile: H264Profile::ConstrainedBaseline,
            vui_frame_rate: false,
        }
    }
}

#[derive(Debug, Error)]
pub enum EncoderError {
    #[error("invalid encoder configuration")]
    InvalidConfig,
    #[error("invalid buffer address or size")]
    InvalidBuffer,
    #[error("rate-control configuration rejected: {0}")]
    RateControl(#[from] RcError),
    #[error("H.264 header generation failed: {0}")]
    Header(#[from] H264Error),
    #[error("register configuration rejected: {0}")]
    Register(#[from] RegisterError),
    #[error("a frame is already in flight")]
    FramePending,
    #[error("no frame is in flight")]
    NoPendingFrame,
}

/// The programmed register file and byte range for one picture.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FrameJob {
    pub registers: Registers,
    header: [u8; HEADER_MAX],
    header_len: usize,
    /// Offset where the core starts writing, after whole header words.
    pub stream_offset: usize,
    /// 8-byte-aligned bytes available from `stream_offset`.
    pub stream_bytes: usize,
    pub intra: bool,
}

impl FrameJob {
    pub fn header(&self) -> &[u8] {
        &self.header[..self.header_len]
    }

    pub fn header_len(&self) -> usize {
        self.header_len
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CompletedFrame {
    pub intra: bool,
    /// Header bytes plus the core's reported stream bytes, clamped to the
    /// caller's destination buffer.
    pub bytes: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct PendingFrame {
    intra: bool,
    header_len: usize,
    dst_size: usize,
}

pub struct H264Encoder {
    video: EncoderConfig,
    rc_cfg: RcConfig,
    rc_dirty: bool,
    rc: Rc,
    gop: Gop,
    frames: FrameStores,
    frame_num: u32,
    idr_pic_id: u32,
    nal_offset: usize,
    nal_bytes: usize,
    cabac_offset: usize,
    scratch_bytes: usize,
    pending: Option<PendingFrame>,
}

impl H264Encoder {
    pub fn new(video: EncoderConfig, rc_cfg: RcConfig) -> Result<Self, EncoderError> {
        validate_video(&video)?;
        let (coded_width, coded_height) = coded_size(&video);
        let rc_cfg = normalize_rc(&video, rc_cfg);
        let rc = Rc::new(rc_cfg)?;
        level_for(&video, &rc_cfg)?;
        let frames = FrameStores::new(0, coded_width, coded_height)?;
        let nal_offset = frames_bytes(coded_width, coded_height);
        let nal_bytes = nal_bytes_for(coded_height);
        let cabac_offset = nal_offset.saturating_add(nal_bytes);
        let scratch_bytes = cabac_offset.saturating_add(CABAC_BYTES);
        Ok(Self {
            video,
            rc_cfg,
            rc_dirty: false,
            rc,
            gop: Gop::new(rc_cfg.gop_len),
            frames,
            frame_num: 0,
            idr_pic_id: 0,
            nal_offset,
            nal_bytes,
            cabac_offset,
            scratch_bytes,
            pending: None,
        })
    }

    pub fn frame_store_bytes(&self) -> usize {
        2 * self.frames.luma + 2 * self.frames.chroma
    }

    pub fn nal_offset(&self) -> usize {
        self.nal_offset
    }

    pub fn nal_bytes(&self) -> usize {
        self.nal_bytes
    }

    pub fn cabac_offset(&self) -> usize {
        self.cabac_offset
    }

    pub fn scratch_bytes(&self) -> usize {
        self.scratch_bytes
    }

    pub fn request_intra(&mut self) {
        self.gop.request_intra();
    }

    pub fn reconfigure(&mut self, rc_cfg: RcConfig) -> Result<(), EncoderError> {
        let cfg = normalize_rc(&self.video, rc_cfg);
        Rc::new(cfg)?;
        level_for(&self.video, &cfg)?;
        self.rc_cfg = cfg;
        self.gop.gop = cfg.gop_len;
        self.rc_dirty = true;
        Ok(())
    }

    pub fn program_frame(
        &mut self,
        src_base: u32,
        dst_base: u32,
        dst_size: usize,
        scratch_base: u32,
    ) -> Result<FrameJob, EncoderError> {
        if self.pending.is_some() {
            return Err(EncoderError::FramePending);
        }
        if src_base == 0 || dst_base == 0 || dst_base & 7 != 0 || scratch_base == 0 {
            return Err(EncoderError::InvalidBuffer);
        }

        let intra = self.gop.is_intra() || self.gop.forced();
        let mut header = [0u8; HEADER_MAX];
        let mut header_len = 0;
        let mut msb = 0;
        let mut lsb = 0;
        let mut rem = 0;
        if intra {
            header_len = self.build_header(&mut header)?;
            if dst_size < header_len + MIN_IDR_BUFFER {
                return Err(EncoderError::InvalidBuffer);
            }
            let (bits, high, low) = hdr_remainder(&header[..header_len]);
            rem = bits;
            msb = high;
            lsb = low;
        }
        let base_off = header_len & !7;
        let remaining = dst_size
            .checked_sub(base_off)
            .ok_or(EncoderError::InvalidBuffer)?;
        let stream_bytes = remaining & !7;
        if stream_bytes == 0 {
            return Err(EncoderError::InvalidBuffer);
        }

        let mut rc = self.rc.clone();
        if self.rc_dirty {
            rc.reconfigure(self.rc_cfg)?;
        }
        let mut rc_frame = RcFrame::default();
        rc.before(intra, &mut rc_frame);

        let cfg = H264Config {
            width: self.video.width,
            height: self.video.height,
            input_row_length: self.video.input_row_length,
            rotation: self.video.rotation,
            intra,
            pps_qp: self.video.pps_qp,
            initial_qp: rc_frame.qp,
            qp_min: rc_frame.qp_min,
            qp_max: rc_frame.qp_max,
            frame_num: if intra { 0 } else { self.frame_num },
            idr_pic_id: self.idr_pic_id,
            mad_qp_delta: rc_frame.mad_qp_delta,
            mad_threshold: rc_frame.mad_threshold,
            checkpoint_distance: rc_frame.checkpoint_distance,
            checkpoint_target: rc_frame.checkpoint_target,
            checkpoint_error: rc_frame.checkpoint_error,
            checkpoint_delta_qp: rc_frame.checkpoint_delta_qp,
            ..H264Config::default()
        };
        let mut regs = Registers::new();
        configure_h264(&mut regs, &cfg)?;
        let row = if self.video.input_row_length != 0 {
            self.video.input_row_length
        } else {
            self.video.width
        };
        input_apply(&mut regs, src_base, row, self.video.height)?;
        let control_base = scratch_base.wrapping_add(self.nal_offset as u32);
        let cabac_base = scratch_base.wrapping_add(self.cabac_offset as u32);
        output_apply(
            &mut regs,
            dst_base.wrapping_add(base_off as u32),
            stream_bytes,
            control_base,
            cabac_base,
        )?;
        regs.set(
            registers::H8290_STREAM_HEADER_REMAINDER_BITS_MSB_MSB_ALIGNED,
            msb,
        );
        regs.set(
            registers::H8290_STREAM_HEADER_REMAINDER_BITS_LSB_MSB_ALIGNED,
            lsb,
        );
        regs.set(
            registers::H8290_STREAM_START_OFFSET_AMOUNT_OF_STRMHDRREM_BITS_0,
            rem,
        );
        let mut frames = self.frames;
        frames.base = scratch_base;
        frames.apply(&mut regs);

        self.rc = rc;
        self.rc_dirty = false;
        self.frames = frames;
        if intra {
            self.gop.forced_done();
        }
        self.pending = Some(PendingFrame {
            intra,
            header_len,
            dst_size,
        });
        Ok(FrameJob {
            registers: regs,
            header,
            header_len,
            stream_offset: base_off,
            stream_bytes,
            intra,
        })
    }

    pub fn finish_frame(&mut self, result: &RcResult) -> Result<CompletedFrame, EncoderError> {
        let pending = self.pending.take().ok_or(EncoderError::NoPendingFrame)?;
        self.rc.after(pending.intra, result);
        self.frames.advance();
        self.gop.advance(pending.intra);
        if pending.intra {
            self.frame_num = 1;
            self.idr_pic_id = (self.idr_pic_id + 1) & 15;
        } else {
            self.frame_num = (self.frame_num + 1) & 0xffff;
        }
        let payload = output_bytes(result.bits);
        let bytes = if payload == 0 {
            0
        } else {
            payload
                .saturating_add(pending.header_len & !7)
                .min(pending.dst_size)
        };
        Ok(CompletedFrame {
            intra: pending.intra,
            bytes,
        })
    }

    /// Drop a frame that overran its output buffer. Like [`Self::abort_frame`],
    /// but also raises the QP so the retry can fit.
    pub fn overflow_frame(&mut self) -> Result<(), EncoderError> {
        let pending = self.pending.ok_or(EncoderError::NoPendingFrame)?;
        self.rc.overflow(pending.intra);
        self.abort_frame()
    }

    pub fn abort_frame(&mut self) -> Result<(), EncoderError> {
        self.pending.take().ok_or(EncoderError::NoPendingFrame)?;
        self.gop.restart();
        Ok(())
    }

    fn build_header(&self, out: &mut [u8; HEADER_MAX]) -> Result<usize, EncoderError> {
        let (width, height) = coded_size(&self.video);
        let mut sps = Sps {
            level_idc: level_for(&self.video, &self.rc_cfg)?,
            constraint_set1: self.video.profile != H264Profile::Baseline,
            ..Sps::default()
        };
        if self.video.vui_frame_rate {
            sps.vui.num_units_in_tick = self.rc_cfg.fps_den;
            sps.vui.time_scale = self.rc_cfg.fps_num.saturating_mul(2);
            sps.vui.fixed_frame_rate = true;
        }
        sps.set_geometry(width, height, self.video.rotation)?;
        let pps = Pps {
            pic_init_qp_minus26: self.video.pps_qp as i32 - 26,
            ..Pps::default()
        };
        Ok(write_headers(out, &sps, &pps)?)
    }
}

fn coded_size(video: &EncoderConfig) -> (u32, u32) {
    match video.rotation {
        Rotation::None => (video.width, video.height),
        Rotation::Clockwise90 | Rotation::Clockwise270 => (video.height, video.width),
    }
}

pub(crate) fn validate_video(video: &EncoderConfig) -> Result<(), EncoderError> {
    if video.width == 0 || video.height == 0 {
        return Err(EncoderError::InvalidConfig);
    }
    if video.width > 1280 || video.height > 1024 {
        return Err(EncoderError::InvalidConfig);
    }
    if video.width & 3 != 0 || video.height & 1 != 0 {
        return Err(EncoderError::InvalidConfig);
    }
    let row = if video.input_row_length != 0 {
        video.input_row_length
    } else {
        video.width
    };
    if row & 1 != 0 || row < video.width || row > registers::MAX_ROW_LENGTH {
        return Err(EncoderError::InvalidConfig);
    }
    if video.pps_qp > 51 {
        return Err(EncoderError::InvalidConfig);
    }
    Ok(())
}

/// The configured level, or the lowest one from the reference driver's 3.0 up,
/// whose Table A-1 limits cover the stream.
fn level_for(video: &EncoderConfig, rc: &RcConfig) -> Result<u32, EncoderError> {
    // (level_idc, macroblocks per second, macroblocks per frame, bits per second)
    const LEVELS: [(u32, u64, u64, u32); 16] = [
        (10, 1_485, 99, 64_000),
        (11, 3_000, 396, 192_000),
        (12, 6_000, 396, 384_000),
        (13, 11_880, 396, 768_000),
        (20, 11_880, 396, 2_000_000),
        (21, 19_800, 792, 4_000_000),
        (22, 20_250, 1_620, 4_000_000),
        (30, 40_500, 1_620, 10_000_000),
        (31, 108_000, 3_600, 14_000_000),
        (32, 216_000, 5_120, 20_000_000),
        (40, 245_760, 8_192, 20_000_000),
        (41, 245_760, 8_192, 50_000_000),
        (42, 522_240, 8_704, 50_000_000),
        (50, 589_824, 22_080, 135_000_000),
        (51, 983_040, 36_864, 240_000_000),
        (52, 2_073_600, 36_864, 240_000_000),
    ];
    let cols = u64::from(video.width.div_ceil(16));
    let rows = u64::from(video.height.div_ceil(16));
    let frame = cols * rows;
    let rate = (frame * u64::from(rc.fps_num)).div_ceil(u64::from(rc.fps_den));
    let longest = cols.max(rows);
    LEVELS
        .iter()
        .filter(|level| match video.level_idc {
            0 => level.0 >= 30,
            wanted => level.0 == wanted,
        })
        .find(|&&(_, max_rate, max_frame, max_bits)| {
            rate <= max_rate
                && frame <= max_frame
                && longest * longest <= 8 * max_frame
                && rc.bitrate <= max_bits
        })
        .map(|level| level.0)
        .ok_or(EncoderError::InvalidConfig)
}

fn normalize_rc(video: &EncoderConfig, mut rc_cfg: RcConfig) -> RcConfig {
    let (width, height) = coded_size(video);
    rc_cfg.width = width;
    rc_cfg.height = height;
    rc_cfg
}

fn nal_bytes_for(height: u32) -> usize {
    let rows = height.div_ceil(16).saturating_add(NAL_SPARE) as usize;
    (rows * 4 + 7) & !7
}

#[cfg(test)]
mod tests;
