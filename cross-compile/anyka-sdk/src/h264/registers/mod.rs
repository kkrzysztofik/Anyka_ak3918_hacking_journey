// SPDX-License-Identifier: GPL-3.0-or-later
//! Hantro 8290 register fields and H.264 job setup.
//!
//! Ported from OpenIPC/linux `ak-venc-regs.h`, `ak-venc-hw.c`, and the
//! H.264 job path in `ak-venc.c`, copyright (C) 2026 Alex Zhang,
//! GPL-2.0-or-later. Register values are validated against a host harness
//! that compiles the reference C code.

use super::Rotation;
use super::rc::{
    CHECKPOINTS, DELTAS, ERRORS, RcResult, dmv_penalty_1p, dmv_penalty_4p, intra4x4_favor,
    skip_penalty,
};
use thiserror::Error;

pub const REGISTER_COUNT: usize = 320;
pub const FIRST_WRITTEN_REG: usize = 1;
pub const LAST_WRITTEN_REG: usize = 0x3e;
pub const ENABLE_REG: usize = 14;

/// Largest stride the 14-bit input row-length field holds.
pub const MAX_ROW_LENGTH: u32 = H8290_INPUT_LUMINANCE_ROW_LENGTH.extract(u32::MAX);

const MODE_H264: u32 = 3;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum RegisterError {
    #[error("invalid picture geometry")]
    InvalidGeometry,
    #[error("invalid QP configuration")]
    InvalidQp,
    #[error("invalid MAD configuration")]
    InvalidMad,
    #[error("invalid input frame geometry")]
    InvalidInput,
    #[error("invalid output stream buffer")]
    InvalidOutput,
}

/// One field inside the 320-word register file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Field {
    reg: u16,
    shift: u8,
    mask: u32,
}

impl Field {
    const fn new(reg: u16, shift: u8, mask: u32) -> Self {
        Self { reg, shift, mask }
    }

    pub const fn reg(self) -> usize {
        self.reg as usize
    }

    pub const fn mask(self) -> u32 {
        self.mask
    }

    pub const fn extract(self, value: u32) -> u32 {
        (value & self.mask) >> self.shift
    }
}

macro_rules! field {
    ($name:ident, $reg:expr, $shift:expr, $mask:expr) => {
        pub const $name: Field = Field::new($reg, $shift, $mask);
    };
}

field!(H8290_ENCODING_MODE, 14, 1, 0x00000006);
field!(H8290_IRQ_BUS_ERROR_OR_TIMEOUT_STATUS_BIT, 1, 3, 0x00000008);
field!(H8290_IRQ_SW_RESET_STATUS_BIT, 1, 4, 0x00000010);
field!(H8290_IRQ_FRAME_READY_STATUS_BIT, 1, 2, 0x00000004);
field!(H8290_IRQ_BUFFER_FULL_STATUS_BIT, 1, 5, 0x00000020);
field!(H8290_ENCODED_PICTURE_TYPE, 14, 3, 0x00000018);
field!(H8290_ENCODED_WIDTH, 14, 19, 0x0ff80000);
field!(H8290_ENCODED_HEIGHT, 14, 10, 0x0007fc00);
field!(
    H8290_ENABLE_WRITING_SIZE_OF_EACH_NAL_UNIT_TO_BASECONTROL_NALS,
    14,
    29,
    0x20000000
);
field!(H8290_ENABLE_INTERRUPT_FOR_TIMEOUT, 14, 31, 0x80000000);
field!(H8290_INPUT_LUMINANCE_ROW_LENGTH, 15, 12, 0x03fff000);
field!(
    H8290_OVERFILL_PIXELS_ON_RIGHT_EDGE_OF_IMAGE_DIV4_0,
    15,
    10,
    0x00000c00
);
field!(
    H8290_OVERFILL_PIXELS_ON_BOTTOM_EDGE_OF_IMAGE,
    15,
    6,
    0x000003c0
);
field!(H8290_INPUT_IMAGE_FORMAT, 15, 2, 0x0000003c);
field!(H8290_INPUT_IMAGE_ROTATION, 15, 0, 0x00000003);
field!(H8290_H_264_PIC_INIT_QP_IN_PPS_0_51, 16, 26, 0xfc000000);
field!(H8290_H_264_CHROMA_QP_INDEX_OFFSET_12_12, 16, 13, 0x0003e000);
field!(
    H8290_H_264_SLICE_FILTER_ALPHA_C0_OFFSET_DIV2_6_6,
    16,
    22,
    0x03c00000
);
field!(
    H8290_H_264_SLICE_FILTER_BETA_OFFSET_DIV2_6_6,
    16,
    18,
    0x003c0000
);
field!(H8290_H_264_DEBLOCKING_FILTER_MODE, 16, 5, 0x00000060);
field!(
    H8290_H_264_CONSTRAINED_INTRA_PREDICTION_ENABLE,
    16,
    0,
    0x00000001
);
field!(H8290_H_264_PIC_PARAMETER_SET_ID, 17, 24, 0xff000000);
field!(H8290_H_264_FRAME_NUM, 18, 0, 0x0000ffff);
field!(H8290_H_264_IDR_PICTURE_ID, 16, 1, 0x0000001e);
field!(H8290_H_264_SLICE_SIZE, 18, 23, 0x3f800000);
field!(H8290_H_264_CABAC_ENABLE, 18, 18, 0x00040000);
field!(H8290_H_264_CABAC_INITIAL_IDC, 18, 19, 0x00180000);
field!(H8290_H_264_TRANSFORM_8X8_ENABLE, 18, 21, 0x00200000);
field!(H8290_H_264_STREAM_MODE, 18, 16, 0x00010000);
field!(H8290_H_264_DISABLE_QUARTER_PIXEL_MVS, 18, 22, 0x00400000);
field!(H8290_H_264_INTER_4X4_MODE_RESTRICTION, 18, 17, 0x00020000);
field!(
    H8290_H_264_DIFFERENTIAL_MV_PENALTY_FOR_1P_QP_ME,
    19,
    0,
    0x000003ff
);
field!(
    H8290_H_264_DIFFERENTIAL_MV_PENALTY_FOR_4P_ME,
    19,
    10,
    0x000ffc00
);
field!(H8290_H_264_SKIP_MACROBLOCK_MODE_PENALTY, 21, 24, 0xff000000);
field!(
    H8290_H_264_INTER_MB_MODE_FAVOR_IN_INTRA_INTER,
    21,
    0,
    0x0000ffff
);
field!(
    H8290_H_264_INTRA_PREDICTION_PREVIOUS_4X4_MODE_FAVOR,
    17,
    16,
    0x00ff0000
);
field!(
    H8290_H_264_INTRA_PREDICTION_INTRA_16X16_MODE_FAVOR,
    17,
    0,
    0x0000ffff
);
field!(H8290_INITIAL_QP, 27, 26, 0xfc000000);
field!(H8290_MAXIMUM_QP, 27, 20, 0x03f00000);
field!(H8290_MINIMUM_QP, 27, 14, 0x000fc000);
field!(H8290_MAD_BASED_QP_ADJUSTMENT, 25, 28, 0xf0000000);
field!(H8290_MAD_THRESHOLD_DIV256, 25, 22, 0x0fc00000);
field!(
    H8290_INTRA_AREA_LEFT_MB_COLUMN_INSIDE_AREA_0,
    56,
    24,
    0xff000000
);
field!(
    H8290_INTRA_AREA_RIGHT_MB_COLUMN_OUTSIDE_AREA_0,
    56,
    16,
    0x00ff0000
);
field!(H8290_INTRA_AREA_TOP_MB_ROW_INSIDE_AREA_0, 56, 8, 0x0000ff00);
field!(
    H8290_INTRA_AREA_BOTTOM_MB_ROW_OUTSIDE_AREA_0,
    56,
    0,
    0x000000ff
);
field!(
    H8290_2ND_ROI_AREA_LEFT_MB_COLUMN_INSIDE_AREA,
    61,
    24,
    0xff000000
);
field!(
    H8290_2ND_ROI_AREA_RIGHT_MB_COLUMN_INSIDE_AREA,
    61,
    16,
    0x00ff0000
);
field!(H8290_2ND_ROI_AREA_TOP_MB_ROW_INSIDE_AREA, 61, 8, 0x0000ff00);
field!(
    H8290_2ND_ROI_AREA_BOTTOM_MB_ROW_INSIDE_AREA,
    61,
    0,
    0x000000ff
);
field!(H8290_1ST_ROI_AREA_DELTA_QP, 62, 4, 0x000000f0);
field!(H8290_2ND_ROI_AREA_DELTA_QP, 62, 0, 0x0000000f);
field!(H8290_MVC_VIEW_ID_0, 62, 13, 0x0000e000);
field!(H8290_MVC_ANCHOR_PIC_FLAG, 62, 9, 0x00000200);
field!(H8290_CHECKPOINT_DISTANCE_MB_0_DISABLED_0, 27, 0, 0x00001fff);
field!(
    H8290_CHECKPOINT_1_WORD_TARGET_USAGE_DIV32_0,
    28,
    16,
    0xffff0000
);
field!(
    H8290_CHECKPOINT_2_WORD_TARGET_USAGE_DIV32_0,
    28,
    0,
    0x0000ffff
);
field!(
    H8290_CHECKPOINT_3_WORD_TARGET_USAGE_DIV32_0,
    29,
    16,
    0xffff0000
);
field!(
    H8290_CHECKPOINT_4_WORD_TARGET_USAGE_DIV32_0,
    29,
    0,
    0x0000ffff
);
field!(
    H8290_CHECKPOINT_5_WORD_TARGET_USAGE_DIV32_0,
    30,
    16,
    0xffff0000
);
field!(
    H8290_CHECKPOINT_6_WORD_TARGET_USAGE_DIV32_0,
    30,
    0,
    0x0000ffff
);
field!(
    H8290_CHECKPOINT_7_WORD_TARGET_USAGE_DIV32_0,
    31,
    16,
    0xffff0000
);
field!(
    H8290_CHECKPOINT_8_WORD_TARGET_USAGE_DIV32_0,
    31,
    0,
    0x0000ffff
);
field!(
    H8290_CHECKPOINT_9_WORD_TARGET_USAGE_DIV32_0,
    32,
    16,
    0xffff0000
);
field!(
    H8290_CHECKPOINT_10_WORD_TARGET_USAGE_DIV32_0,
    32,
    0,
    0x0000ffff
);
field!(H8290_CHECKPOINT_WORD_ERROR_1_DIV4_32768, 33, 16, 0xffff0000);
field!(H8290_CHECKPOINT_WORD_ERROR_2_DIV4_32768, 33, 0, 0x0000ffff);
field!(H8290_CHECKPOINT_WORD_ERROR_3_DIV4_32768, 34, 16, 0xffff0000);
field!(H8290_CHECKPOINT_WORD_ERROR_4_DIV4_32768, 34, 0, 0x0000ffff);
field!(H8290_CHECKPOINT_WORD_ERROR_5_DIV4_32768, 35, 16, 0xffff0000);
field!(H8290_CHECKPOINT_WORD_ERROR_6_DIV4_32768, 35, 0, 0x0000ffff);
field!(H8290_CHECKPOINT_DELTA_QP_1_8, 36, 24, 0x0f000000);
field!(H8290_CHECKPOINT_DELTA_QP_2_8, 36, 20, 0x00f00000);
field!(H8290_CHECKPOINT_DELTA_QP_3_8, 36, 16, 0x000f0000);
field!(H8290_CHECKPOINT_DELTA_QP_4_8, 36, 12, 0x0000f000);
field!(H8290_CHECKPOINT_DELTA_QP_5_8, 36, 8, 0x00000f00);
field!(H8290_CHECKPOINT_DELTA_QP_6_8, 36, 4, 0x000000f0);
field!(H8290_CHECKPOINT_DELTA_QP_7_8, 36, 0, 0x0000000f);
field!(H8290_BASE_ADDRESS_FOR_OUTPUT_STREAM_DATA, 5, 0, 0xffffffff);
field!(H8290_BASE_ADDRESS_FOR_OUTPUT_CONTROL_DATA, 6, 0, 0xffffffff);
field!(H8290_BASE_ADDRESS_FOR_REFERENCE_LUMA, 7, 0, 0xffffffff);
field!(H8290_BASE_ADDRESS_FOR_REFERENCE_CHROMA, 8, 0, 0xffffffff);
field!(H8290_BASE_ADDRESS_FOR_RECONSTRUCTED_LUMA, 9, 0, 0xffffffff);
field!(
    H8290_BASE_ADDRESS_FOR_RECONSTRUCTED_CHROMA,
    10,
    0,
    0xffffffff
);
field!(H8290_BASE_ADDRESS_FOR_INPUT_PICTURE_LUMA, 11, 0, 0xffffffff);
field!(H8290_BASE_ADDRESS_FOR_INPUT_PICTURE_CB, 12, 0, 0xffffffff);
field!(H8290_BASE_ADDRESS_FOR_INPUT_PICTURE_CR, 13, 0, 0xffffffff);
field!(
    H8290_BASE_ADDRESS_FOR_CABAC_CONTEXT_TABLES,
    51,
    0,
    0xffffffff
);
field!(
    H8290_STREAM_BUFFER_LIMIT_64BIT_ADDRESSES_OUTPUT_STREAM_SIZE_B,
    24,
    0,
    0xffffffff
);
field!(H8290_QP_SUM_DIV2_OUTPUT, 25, 0, 0x001fffff);
field!(H8290_RLC_CODEWORD_COUNT_DIV4_OUTPUT, 37, 0, 0x007fffff);
field!(
    H8290_MACROBLOCK_COUNT_WITH_MAD_VALUE_UNDER_THRESHOLD_OUTPUT,
    38,
    16,
    0xffff0000
);
field!(H8290_MB_COUNT_OUTPUT, 38, 0, 0x0000ffff);
field!(
    H8290_STREAM_HEADER_REMAINDER_BITS_MSB_MSB_ALIGNED,
    22,
    0,
    0xffffffff
);
field!(
    H8290_STREAM_HEADER_REMAINDER_BITS_LSB_MSB_ALIGNED,
    23,
    0,
    0xffffffff
);
field!(
    H8290_STREAM_START_OFFSET_AMOUNT_OF_STRMHDRREM_BITS_0,
    37,
    23,
    0x1f800000
);
field!(H8290_BURST_LENGTH, 2, 8, 0x00003f00);
field!(H8290_ENABLE_CLOCK_GATING, 2, 4, 0x00000010);
field!(H8290_ENABLE_INPUT_SWAP_8_BITS, 2, 0, 0x00000001);
field!(H8290_ENABLE_INPUT_SWAP_16_BITS, 2, 14, 0x00004000);
field!(H8290_ENABLE_INPUT_SWAP_32_BITS, 2, 2, 0x00000004);
field!(H8290_ENABLE_OUTPUT_SWAP_8_BITS, 2, 1, 0x00000002);
field!(H8290_ENABLE_OUTPUT_SWAP_16_BITS, 2, 15, 0x00008000);
field!(H8290_ENABLE_OUTPUT_SWAP_32_BITS, 2, 3, 0x00000008);

/// The 320-word Hantro 8290 register file for one encoder context.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Registers {
    reg: [u32; REGISTER_COUNT],
}

impl Default for Registers {
    fn default() -> Self {
        Self {
            reg: [0; REGISTER_COUNT],
        }
    }
}

impl Registers {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn set(&mut self, field: Field, value: u32) {
        let reg = &mut self.reg[field.reg as usize];
        *reg = (*reg & !field.mask) | ((value << u32::from(field.shift)) & field.mask);
    }

    pub fn get(&self, field: Field) -> u32 {
        (self.reg[field.reg as usize] & field.mask) >> u32::from(field.shift)
    }

    pub fn raw(&self) -> &[u32; REGISTER_COUNT] {
        &self.reg
    }

    /// Read the five per-frame result fields into the rate controller's input.
    pub fn read_result(&self) -> RcResult {
        decode_result_words(
            self.reg[H8290_STREAM_BUFFER_LIMIT_64BIT_ADDRESSES_OUTPUT_STREAM_SIZE_B.reg()],
            self.reg[H8290_QP_SUM_DIV2_OUTPUT.reg()],
            self.reg[H8290_RLC_CODEWORD_COUNT_DIV4_OUTPUT.reg()],
            self.reg[H8290_MB_COUNT_OUTPUT.reg()],
        )
    }

    /// Write swreg1..0x3e with the enable bit clear, then write swreg14 with
    /// it set. H.264 has no quantiser bank to interleave; the core starts
    /// on the final write.
    pub fn write_frame<F: FnMut(u32, u32)>(&self, mut write: F) {
        for reg in FIRST_WRITTEN_REG..=LAST_WRITTEN_REG {
            let mut value = self.reg[reg];
            if reg == ENABLE_REG {
                value &= !1;
            }
            write((reg as u32) * 4, value);
        }
        write((ENABLE_REG as u32) * 4, self.reg[ENABLE_REG] | 1);
    }
}

/// Decode the five result fields from their raw register words. The MMIO
/// backend reads swreg24, 25, 37 and 38 directly and passes them here.
pub fn decode_result_words(
    stream_limit: u32,
    qp_sum: u32,
    rlc_output: u32,
    mb_count: u32,
) -> RcResult {
    RcResult {
        bits: H8290_STREAM_BUFFER_LIMIT_64BIT_ADDRESSES_OUTPUT_STREAM_SIZE_B.extract(stream_limit),
        qp_sum_div2: H8290_QP_SUM_DIV2_OUTPUT.extract(qp_sum),
        rlc_div4: H8290_RLC_CODEWORD_COUNT_DIV4_OUTPUT.extract(rlc_output),
        mb_count: H8290_MB_COUNT_OUTPUT.extract(mb_count),
        mad_under: H8290_MACROBLOCK_COUNT_WITH_MAD_VALUE_UNDER_THRESHOLD_OUTPUT.extract(mb_count),
    }
}

/// H.264 configuration written into the register file for one picture.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct H264Config {
    pub width: u32,
    pub height: u32,
    pub input_row_length: u32,
    pub rotation: Rotation,
    pub intra: bool,
    pub pps_qp: u32,
    pub initial_qp: u32,
    pub qp_min: u32,
    pub qp_max: u32,
    pub frame_num: u32,
    pub idr_pic_id: u32,
    pub chroma_qp_index_offset: i32,
    pub deblocking_mode: u32,
    pub constrained_intra_pred: bool,
    pub filter_alpha_offset_div2: i32,
    pub filter_beta_offset_div2: i32,
    pub mad_qp_delta: i32,
    pub mad_threshold: u32,
    pub checkpoint_distance: u32,
    pub checkpoint_target: [u16; CHECKPOINTS],
    pub checkpoint_error: [i16; ERRORS],
    pub checkpoint_delta_qp: [i8; DELTAS],
}

impl Default for H264Config {
    fn default() -> Self {
        Self {
            width: 1280,
            height: 720,
            input_row_length: 0,
            rotation: Rotation::None,
            intra: true,
            pps_qp: 30,
            initial_qp: 30,
            qp_min: 20,
            qp_max: 51,
            frame_num: 0,
            idr_pic_id: 0,
            chroma_qp_index_offset: 0,
            deblocking_mode: 0,
            constrained_intra_pred: false,
            filter_alpha_offset_div2: 0,
            filter_beta_offset_div2: 0,
            mad_qp_delta: 0,
            mad_threshold: 8,
            checkpoint_distance: 0,
            checkpoint_target: [0; CHECKPOINTS],
            checkpoint_error: [0; ERRORS],
            checkpoint_delta_qp: [0; DELTAS],
        }
    }
}

impl H264Config {
    pub fn validate(&self) -> Result<(), RegisterError> {
        if self.width == 0 || self.height == 0 || self.width & 3 != 0 {
            return Err(RegisterError::InvalidGeometry);
        }
        if self.initial_qp > 51 || self.pps_qp > 51 {
            return Err(RegisterError::InvalidQp);
        }
        if !(-8..=7).contains(&self.mad_qp_delta) || self.mad_threshold > 63 {
            return Err(RegisterError::InvalidMad);
        }
        Ok(())
    }
}

fn rotation_code(rotation: Rotation) -> u32 {
    match rotation {
        Rotation::None => 0,
        Rotation::Clockwise90 => 1,
        Rotation::Clockwise270 => 2,
    }
}

fn config_checkpoints(regs: &mut Registers, cfg: &H264Config) {
    const TARGET_FIELDS: [Field; CHECKPOINTS] = [
        H8290_CHECKPOINT_1_WORD_TARGET_USAGE_DIV32_0,
        H8290_CHECKPOINT_2_WORD_TARGET_USAGE_DIV32_0,
        H8290_CHECKPOINT_3_WORD_TARGET_USAGE_DIV32_0,
        H8290_CHECKPOINT_4_WORD_TARGET_USAGE_DIV32_0,
        H8290_CHECKPOINT_5_WORD_TARGET_USAGE_DIV32_0,
        H8290_CHECKPOINT_6_WORD_TARGET_USAGE_DIV32_0,
        H8290_CHECKPOINT_7_WORD_TARGET_USAGE_DIV32_0,
        H8290_CHECKPOINT_8_WORD_TARGET_USAGE_DIV32_0,
        H8290_CHECKPOINT_9_WORD_TARGET_USAGE_DIV32_0,
        H8290_CHECKPOINT_10_WORD_TARGET_USAGE_DIV32_0,
    ];
    const ERROR_FIELDS: [Field; ERRORS] = [
        H8290_CHECKPOINT_WORD_ERROR_1_DIV4_32768,
        H8290_CHECKPOINT_WORD_ERROR_2_DIV4_32768,
        H8290_CHECKPOINT_WORD_ERROR_3_DIV4_32768,
        H8290_CHECKPOINT_WORD_ERROR_4_DIV4_32768,
        H8290_CHECKPOINT_WORD_ERROR_5_DIV4_32768,
        H8290_CHECKPOINT_WORD_ERROR_6_DIV4_32768,
    ];
    const DELTA_FIELDS: [Field; DELTAS] = [
        H8290_CHECKPOINT_DELTA_QP_1_8,
        H8290_CHECKPOINT_DELTA_QP_2_8,
        H8290_CHECKPOINT_DELTA_QP_3_8,
        H8290_CHECKPOINT_DELTA_QP_4_8,
        H8290_CHECKPOINT_DELTA_QP_5_8,
        H8290_CHECKPOINT_DELTA_QP_6_8,
        H8290_CHECKPOINT_DELTA_QP_7_8,
    ];

    regs.set(
        H8290_CHECKPOINT_DISTANCE_MB_0_DISABLED_0,
        cfg.checkpoint_distance,
    );
    if cfg.checkpoint_distance == 0 {
        return;
    }
    for (field, value) in TARGET_FIELDS.into_iter().zip(cfg.checkpoint_target) {
        regs.set(field, u32::from(value));
    }
    for (field, value) in ERROR_FIELDS.into_iter().zip(cfg.checkpoint_error) {
        regs.set(field, u32::from(value as u16));
    }
    for (field, value) in DELTA_FIELDS.into_iter().zip(cfg.checkpoint_delta_qp) {
        regs.set(field, u32::from(value as u8));
    }
}

/// Program the H.264 picture registers. Fields not written here stay as they
/// were; one encoder context owns the whole register file.
pub fn configure_h264(regs: &mut Registers, cfg: &H264Config) -> Result<(), RegisterError> {
    cfg.validate()?;
    let mbw = cfg.width.div_ceil(16);
    let mbh = cfg.height.div_ceil(16);
    let row = if cfg.input_row_length != 0 {
        cfg.input_row_length
    } else {
        cfg.width
    };

    regs.set(H8290_BURST_LENGTH, 16);
    regs.set(H8290_ENABLE_CLOCK_GATING, 1);
    regs.set(H8290_ENABLE_INPUT_SWAP_8_BITS, 1);
    regs.set(H8290_ENABLE_INPUT_SWAP_16_BITS, 1);
    regs.set(H8290_ENABLE_INPUT_SWAP_32_BITS, 1);
    regs.set(H8290_ENABLE_OUTPUT_SWAP_8_BITS, 1);
    regs.set(H8290_ENABLE_OUTPUT_SWAP_16_BITS, 1);
    regs.set(H8290_ENABLE_OUTPUT_SWAP_32_BITS, 1);

    regs.set(H8290_ENCODING_MODE, MODE_H264);
    regs.set(H8290_ENCODED_PICTURE_TYPE, u32::from(cfg.intra));
    regs.set(H8290_ENCODED_WIDTH, mbw);
    regs.set(H8290_ENCODED_HEIGHT, mbh);
    regs.set(
        H8290_ENABLE_WRITING_SIZE_OF_EACH_NAL_UNIT_TO_BASECONTROL_NALS,
        1,
    );
    regs.set(H8290_ENABLE_INTERRUPT_FOR_TIMEOUT, 1);

    regs.set(H8290_INPUT_LUMINANCE_ROW_LENGTH, row);
    regs.set(
        H8290_OVERFILL_PIXELS_ON_RIGHT_EDGE_OF_IMAGE_DIV4_0,
        (mbw * 16 - cfg.width) / 4,
    );
    regs.set(
        H8290_OVERFILL_PIXELS_ON_BOTTOM_EDGE_OF_IMAGE,
        mbh * 16 - cfg.height,
    );
    regs.set(H8290_INPUT_IMAGE_FORMAT, 0);
    regs.set(H8290_INPUT_IMAGE_ROTATION, rotation_code(cfg.rotation));

    regs.set(H8290_H_264_PIC_INIT_QP_IN_PPS_0_51, cfg.pps_qp);
    regs.set(
        H8290_H_264_CHROMA_QP_INDEX_OFFSET_12_12,
        cfg.chroma_qp_index_offset as u32,
    );
    regs.set(
        H8290_H_264_SLICE_FILTER_ALPHA_C0_OFFSET_DIV2_6_6,
        cfg.filter_alpha_offset_div2 as u32,
    );
    regs.set(
        H8290_H_264_SLICE_FILTER_BETA_OFFSET_DIV2_6_6,
        cfg.filter_beta_offset_div2 as u32,
    );
    regs.set(H8290_H_264_DEBLOCKING_FILTER_MODE, cfg.deblocking_mode);
    regs.set(
        H8290_H_264_CONSTRAINED_INTRA_PREDICTION_ENABLE,
        u32::from(cfg.constrained_intra_pred),
    );
    regs.set(H8290_H_264_PIC_PARAMETER_SET_ID, 0);
    regs.set(H8290_H_264_FRAME_NUM, cfg.frame_num);
    regs.set(H8290_H_264_IDR_PICTURE_ID, cfg.idr_pic_id);
    regs.set(H8290_H_264_SLICE_SIZE, 0);
    regs.set(H8290_H_264_CABAC_ENABLE, 0);
    regs.set(H8290_H_264_CABAC_INITIAL_IDC, 0);
    regs.set(H8290_H_264_TRANSFORM_8X8_ENABLE, 0);
    regs.set(H8290_H_264_STREAM_MODE, 0);

    regs.set(H8290_H_264_DISABLE_QUARTER_PIXEL_MVS, 1);
    regs.set(H8290_H_264_INTER_4X4_MODE_RESTRICTION, 1);
    regs.set(
        H8290_H_264_DIFFERENTIAL_MV_PENALTY_FOR_1P_QP_ME,
        dmv_penalty_1p(cfg.initial_qp),
    );
    regs.set(
        H8290_H_264_DIFFERENTIAL_MV_PENALTY_FOR_4P_ME,
        dmv_penalty_4p(cfg.initial_qp),
    );
    regs.set(
        H8290_H_264_SKIP_MACROBLOCK_MODE_PENALTY,
        skip_penalty(cfg.initial_qp),
    );
    regs.set(H8290_H_264_INTER_MB_MODE_FAVOR_IN_INTRA_INTER, 335);
    regs.set(
        H8290_H_264_INTRA_PREDICTION_PREVIOUS_4X4_MODE_FAVOR,
        intra4x4_favor(cfg.initial_qp),
    );
    regs.set(H8290_H_264_INTRA_PREDICTION_INTRA_16X16_MODE_FAVOR, 3335);

    regs.set(H8290_INITIAL_QP, cfg.initial_qp);
    regs.set(H8290_MAXIMUM_QP, cfg.qp_max);
    regs.set(H8290_MINIMUM_QP, cfg.qp_min);
    config_checkpoints(regs, cfg);
    regs.set(H8290_MAD_BASED_QP_ADJUSTMENT, cfg.mad_qp_delta as u32);
    regs.set(H8290_MAD_THRESHOLD_DIV256, cfg.mad_threshold);

    let roi_w = if cfg.rotation == Rotation::None {
        mbw
    } else {
        mbh
    };
    let roi_h = if cfg.rotation == Rotation::None {
        mbh
    } else {
        mbw
    };
    regs.set(H8290_INTRA_AREA_LEFT_MB_COLUMN_INSIDE_AREA_0, roi_w);
    regs.set(H8290_INTRA_AREA_RIGHT_MB_COLUMN_OUTSIDE_AREA_0, roi_w);
    regs.set(H8290_INTRA_AREA_TOP_MB_ROW_INSIDE_AREA_0, roi_h);
    regs.set(H8290_INTRA_AREA_BOTTOM_MB_ROW_OUTSIDE_AREA_0, roi_h);
    regs.set(H8290_2ND_ROI_AREA_LEFT_MB_COLUMN_INSIDE_AREA, roi_w);
    regs.set(H8290_2ND_ROI_AREA_RIGHT_MB_COLUMN_INSIDE_AREA, roi_w);
    regs.set(H8290_2ND_ROI_AREA_TOP_MB_ROW_INSIDE_AREA, roi_h);
    regs.set(H8290_2ND_ROI_AREA_BOTTOM_MB_ROW_INSIDE_AREA, roi_h);
    regs.set(H8290_1ST_ROI_AREA_DELTA_QP, 0);
    regs.set(H8290_2ND_ROI_AREA_DELTA_QP, 0);
    regs.set(H8290_MVC_VIEW_ID_0, 1);
    regs.set(H8290_MVC_ANCHOR_PIC_FLAG, 1);
    Ok(())
}

/// The two frame stores (reference and reconstructed) for one H.264 session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FrameStores {
    pub base: u32,
    pub luma: usize,
    pub chroma: usize,
    /// Which store the next completed frame will use as reconstruction.
    pub recon: bool,
}

fn frame_planes(width: u32, height: u32) -> (usize, usize) {
    let w = (width as usize).div_ceil(16) * 16;
    let h = (height as usize).div_ceil(16) * 16;
    let luma = w * h;
    (luma, luma / 2)
}

pub fn frames_bytes(width: u32, height: u32) -> usize {
    if width == 0 || height == 0 {
        return 0;
    }
    let (luma, chroma) = frame_planes(width, height);
    2 * luma + 2 * chroma
}

impl FrameStores {
    pub fn new(base: u32, width: u32, height: u32) -> Result<Self, RegisterError> {
        if width == 0 || height == 0 {
            return Err(RegisterError::InvalidGeometry);
        }
        let (luma, chroma) = frame_planes(width, height);
        Ok(Self {
            base,
            luma,
            chroma,
            recon: true,
        })
    }

    pub fn apply(&self, regs: &mut Registers) {
        let ref_idx = u32::from(!self.recon);
        let recon_idx = u32::from(self.recon);
        let chroma_base = self.base.wrapping_add((2 * self.luma) as u32);
        regs.set(
            H8290_BASE_ADDRESS_FOR_REFERENCE_LUMA,
            self.base.wrapping_add(self.luma as u32 * ref_idx),
        );
        regs.set(
            H8290_BASE_ADDRESS_FOR_RECONSTRUCTED_LUMA,
            self.base.wrapping_add(self.luma as u32 * recon_idx),
        );
        regs.set(
            H8290_BASE_ADDRESS_FOR_REFERENCE_CHROMA,
            chroma_base.wrapping_add(self.chroma as u32 * ref_idx),
        );
        regs.set(
            H8290_BASE_ADDRESS_FOR_RECONSTRUCTED_CHROMA,
            chroma_base.wrapping_add(self.chroma as u32 * recon_idx),
        );
    }

    pub fn advance(&mut self) {
        self.recon = !self.recon;
    }
}

pub fn input_bytes(row_length: u32, height: u32) -> usize {
    if row_length == 0 || height == 0 || row_length & 1 != 0 || height & 1 != 0 {
        return 0;
    }
    let Some(luma) = (row_length as usize).checked_mul(height as usize) else {
        return 0;
    };
    luma.checked_add(luma / 2).unwrap_or(0)
}

pub fn input_apply(
    regs: &mut Registers,
    base: u32,
    row_length: u32,
    height: u32,
) -> Result<(), RegisterError> {
    if input_bytes(row_length, height) == 0 {
        return Err(RegisterError::InvalidInput);
    }
    let luma = row_length as usize * height as usize;
    regs.set(H8290_BASE_ADDRESS_FOR_INPUT_PICTURE_LUMA, base);
    regs.set(
        H8290_BASE_ADDRESS_FOR_INPUT_PICTURE_CB,
        base.wrapping_add(luma as u32),
    );
    regs.set(
        H8290_BASE_ADDRESS_FOR_INPUT_PICTURE_CR,
        base.wrapping_add((luma + luma / 4) as u32),
    );
    Ok(())
}

pub fn output_apply(
    regs: &mut Registers,
    stream_base: u32,
    stream_bytes: usize,
    control_base: u32,
    cabac_base: u32,
) -> Result<(), RegisterError> {
    if stream_bytes == 0 || stream_bytes & 7 != 0 {
        return Err(RegisterError::InvalidOutput);
    }
    regs.set(H8290_BASE_ADDRESS_FOR_OUTPUT_STREAM_DATA, stream_base);
    regs.set(H8290_BASE_ADDRESS_FOR_OUTPUT_CONTROL_DATA, control_base);
    regs.set(H8290_BASE_ADDRESS_FOR_CABAC_CONTEXT_TABLES, cabac_base);
    regs.set(
        H8290_STREAM_BUFFER_LIMIT_64BIT_ADDRESSES_OUTPUT_STREAM_SIZE_B,
        (stream_bytes / 8) as u32,
    );
    Ok(())
}

pub fn output_bytes(swreg24: u32) -> usize {
    (swreg24 as usize).saturating_add(7) / 8
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum H8290Status {
    Running,
    BusError,
    SwReset,
    FrameReady,
    BufferFull,
}

/// Decode the status bits in swreg1 in the reference's priority order.
pub fn status(swreg1: u32) -> H8290Status {
    if H8290_IRQ_BUS_ERROR_OR_TIMEOUT_STATUS_BIT.extract(swreg1) != 0 {
        H8290Status::BusError
    } else if H8290_IRQ_SW_RESET_STATUS_BIT.extract(swreg1) != 0 {
        H8290Status::SwReset
    } else if H8290_IRQ_FRAME_READY_STATUS_BIT.extract(swreg1) != 0 {
        H8290Status::FrameReady
    } else if H8290_IRQ_BUFFER_FULL_STATUS_BIT.extract(swreg1) != 0 {
        H8290Status::BufferFull
    } else {
        H8290Status::Running
    }
}

#[cfg(test)]
mod tests;
