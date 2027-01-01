use super::*;

const GOLDEN_REGS: &[(usize, u32)] = &[
    (0x02, 0x0000_d01f),
    (0x05, 0x3000_0000),
    (0x06, 0x4000_0000),
    (0x07, 0x1000_0000),
    (0x08, 0x101c_2000),
    (0x09, 0x100e_1000),
    (0x0a, 0x1023_2800),
    (0x0b, 0x2000_0000),
    (0x0c, 0x200e_1000),
    (0x0d, 0x2011_9400),
    (0x0e, 0xa280_b40e),
    (0x0f, 0x0050_0000),
    (0x10, 0x6800_0000),
    (0x11, 0x0026_0d07),
    (0x12, 0x0042_0000),
    (0x13, 0x0001_8465),
    (0x15, 0x1e00_014f),
    (0x16, 0x3c80_0000),
    (0x18, 0x0000_e100),
    (0x19, 0xe300_0000),
    (0x1b, 0x8b35_0000),
    (0x25, 0x0800_0000),
    (0x33, 0x4000_1000),
    (0x38, 0x5050_2d2d),
    (0x3d, 0x5050_2d2d),
    (0x3e, 0x0000_2200),
];

fn golden_config() -> H264Config {
    H264Config {
        width: 1280,
        height: 720,
        input_row_length: 1280,
        rotation: Rotation::None,
        intra: true,
        pps_qp: 26,
        initial_qp: 34,
        qp_min: 20,
        qp_max: 51,
        mad_qp_delta: -2,
        mad_threshold: 12,
        ..H264Config::default()
    }
}

fn golden_registers() -> Registers {
    let mut regs = Registers::new();
    configure_h264(&mut regs, &golden_config()).expect("config");
    let frames = FrameStores::new(0x1000_0000, 1280, 720).expect("frames");
    input_apply(&mut regs, 0x2000_0000, 1280, 720).expect("input");
    output_apply(&mut regs, 0x3000_0000, 460_800, 0x4000_0000, 0x4000_1000).expect("output");
    regs.set(
        H8290_STREAM_HEADER_REMAINDER_BITS_MSB_MSB_ALIGNED,
        0x3c80_0000,
    );
    regs.set(H8290_STREAM_HEADER_REMAINDER_BITS_LSB_MSB_ALIGNED, 0);
    regs.set(H8290_STREAM_START_OFFSET_AMOUNT_OF_STRMHDRREM_BITS_0, 16);
    frames.apply(&mut regs);
    regs
}

#[test]
fn test_h264_config_defaults_match_reference() {
    let c = H264Config::default();
    assert_eq!((c.width, c.height), (1280, 720));
    assert_eq!(c.input_row_length, 0);
    assert_eq!(c.rotation, Rotation::None);
    assert!(c.intra);
    assert_eq!(c.pps_qp, 30);
    assert_eq!(c.initial_qp, 30);
    assert_eq!((c.qp_min, c.qp_max), (20, 51));
    assert_eq!((c.frame_num, c.idr_pic_id), (0, 0));
    assert_eq!(c.chroma_qp_index_offset, 0);
    assert_eq!(c.deblocking_mode, 0);
    assert!(!c.constrained_intra_pred);
    assert_eq!(
        (c.filter_alpha_offset_div2, c.filter_beta_offset_div2),
        (0, 0)
    );
    assert_eq!((c.mad_qp_delta, c.mad_threshold), (0, 8));
    assert_eq!(c.checkpoint_distance, 0);
    assert_eq!(c.checkpoint_target, [0; CHECKPOINTS]);
    assert_eq!(c.checkpoint_error, [0; ERRORS]);
    assert_eq!(c.checkpoint_delta_qp, [0; DELTAS]);
}

#[test]
fn test_h264_register_config_matches_reference_dump() {
    let regs = golden_registers();
    let raw = regs.raw();
    assert_eq!(raw[0], 0);
    for (reg, &value) in raw.iter().enumerate().take(0x3e + 1).skip(1) {
        let expected = GOLDEN_REGS
            .iter()
            .find(|(index, _)| *index == reg)
            .map(|(_, value)| *value)
            .unwrap_or(0);
        assert_eq!(value, expected, "register {reg:#x}");
    }
    for (reg, &value) in raw.iter().enumerate().skip(0x3f) {
        assert_eq!(value, 0, "register {reg:#x}");
    }
    assert_eq!(regs.get(H8290_ENCODING_MODE), 3);
    assert_eq!(regs.get(H8290_ENCODED_PICTURE_TYPE), 1);
    assert_eq!(regs.get(H8290_ENCODED_WIDTH), 80);
    assert_eq!(regs.get(H8290_ENCODED_HEIGHT), 45);
    assert_eq!(regs.get(H8290_MAD_BASED_QP_ADJUSTMENT), 14);
}

#[test]
fn test_h264_write_frame_order_and_enable_bit() {
    let regs = golden_registers();
    let mut writes = Vec::new();
    regs.write_frame(|off, value| writes.push((off, value)));
    assert_eq!(writes.len(), 63);
    for reg in 1..=0x3e {
        let expected = if reg == ENABLE_REG {
            regs.raw()[reg] & !1
        } else {
            regs.raw()[reg]
        };
        assert_eq!(writes[reg - 1], ((reg as u32) * 4, expected));
    }
    assert_eq!(writes[13], (56, 0xa280_b40e));
    assert_eq!(writes[62], (56, 0xa280_b40f));
    assert_eq!(writes.last().copied(), Some((56, regs.raw()[14] | 1)));
}

#[test]
fn test_h264_geometry_and_frame_store_sizes_match_reference() {
    assert_eq!(frames_bytes(1280, 720), 2_764_800);
    assert_eq!(frames_bytes(640, 360), 706_560);
    assert_eq!(frames_bytes(0, 360), 0);
    assert_eq!(input_bytes(1280, 720), 1_382_400);
    assert_eq!(input_bytes(640, 360), 345_600);
    assert_eq!(input_bytes(641, 360), 0);
    assert_eq!(output_bytes(0), 0);
    assert_eq!(output_bytes(1), 1);
    assert_eq!(output_bytes(7), 1);
    assert_eq!(output_bytes(8), 1);
    assert_eq!(output_bytes(9), 2);
    assert_eq!(output_bytes(460_800), 57_600);
}

#[test]
fn test_input_bytes_returns_zero_on_arithmetic_overflow() {
    assert_eq!(input_bytes(u32::MAX - 1, u32::MAX - 1), 0);
}

#[test]
fn test_h264_frame_stores_apply_and_advance() {
    let mut frames = FrameStores::new(0x1000_0000, 1280, 720).expect("frames");
    assert_eq!(frames.luma, 921_600);
    assert_eq!(frames.chroma, 460_800);
    assert!(frames.recon);
    let mut regs = Registers::new();
    frames.apply(&mut regs);
    assert_eq!(regs.get(H8290_BASE_ADDRESS_FOR_REFERENCE_LUMA), 0x1000_0000);
    assert_eq!(
        regs.get(H8290_BASE_ADDRESS_FOR_RECONSTRUCTED_LUMA),
        0x100e_1000
    );
    assert_eq!(
        regs.get(H8290_BASE_ADDRESS_FOR_REFERENCE_CHROMA),
        0x101c_2000
    );
    assert_eq!(
        regs.get(H8290_BASE_ADDRESS_FOR_RECONSTRUCTED_CHROMA),
        0x1023_2800
    );
    frames.advance();
    assert!(!frames.recon);
    frames.apply(&mut regs);
    assert_eq!(regs.get(H8290_BASE_ADDRESS_FOR_REFERENCE_LUMA), 0x100e_1000);
    assert_eq!(
        regs.get(H8290_BASE_ADDRESS_FOR_RECONSTRUCTED_LUMA),
        0x1000_0000
    );
    assert_eq!(
        regs.get(H8290_BASE_ADDRESS_FOR_REFERENCE_CHROMA),
        0x1023_2800
    );
    assert_eq!(
        regs.get(H8290_BASE_ADDRESS_FOR_RECONSTRUCTED_CHROMA),
        0x101c_2000
    );
    assert!(FrameStores::new(0, 0, 720).is_err());
}

#[test]
fn test_h264_input_and_output_apply_validation() {
    let mut regs = Registers::new();
    input_apply(&mut regs, 0x2000_0000, 1280, 720).expect("input");
    assert_eq!(
        regs.get(H8290_BASE_ADDRESS_FOR_INPUT_PICTURE_LUMA),
        0x2000_0000
    );
    assert_eq!(
        regs.get(H8290_BASE_ADDRESS_FOR_INPUT_PICTURE_CB),
        0x200e_1000
    );
    assert_eq!(
        regs.get(H8290_BASE_ADDRESS_FOR_INPUT_PICTURE_CR),
        0x2011_9400
    );
    assert!(input_apply(&mut regs, 0, 0, 720).is_err());
    assert!(input_apply(&mut regs, 0, 641, 360).is_err());

    output_apply(&mut regs, 0x3000_0000, 460_800, 0x4000_0000, 0x4000_1000).expect("output");
    assert_eq!(
        regs.get(H8290_BASE_ADDRESS_FOR_OUTPUT_STREAM_DATA),
        0x3000_0000
    );
    assert_eq!(
        regs.get(H8290_BASE_ADDRESS_FOR_OUTPUT_CONTROL_DATA),
        0x4000_0000
    );
    assert_eq!(
        regs.get(H8290_BASE_ADDRESS_FOR_CABAC_CONTEXT_TABLES),
        0x4000_1000
    );
    assert_eq!(
        regs.get(H8290_STREAM_BUFFER_LIMIT_64BIT_ADDRESSES_OUTPUT_STREAM_SIZE_B),
        57_600
    );
    assert!(output_apply(&mut regs, 0, 0, 0, 0).is_err());
    assert!(output_apply(&mut regs, 0, 12, 0, 0).is_err());
}

#[test]
fn test_h264_config_rejects_invalid_values() {
    let mut regs = Registers::new();
    let bad = [
        H264Config {
            width: 0,
            ..H264Config::default()
        },
        H264Config {
            height: 0,
            ..H264Config::default()
        },
        H264Config {
            width: 641,
            ..H264Config::default()
        },
        H264Config {
            initial_qp: 52,
            ..H264Config::default()
        },
        H264Config {
            pps_qp: 52,
            ..H264Config::default()
        },
        H264Config {
            mad_qp_delta: -9,
            ..H264Config::default()
        },
        H264Config {
            mad_qp_delta: 8,
            ..H264Config::default()
        },
        H264Config {
            mad_threshold: 64,
            ..H264Config::default()
        },
    ];
    for cfg in bad {
        assert!(configure_h264(&mut regs, &cfg).is_err());
    }
}

#[test]
fn test_h264_checkpoint_fields_match_reference() {
    let targets = [57, 115, 173, 230, 288, 346, 403, 461, 519, 576];
    let errors = [-690, -460, -230, 230, 460, 690];
    let deltas = [-3, -2, -1, 0, 1, 2, 3];
    let cfg = H264Config {
        width: 640,
        height: 360,
        input_row_length: 640,
        pps_qp: 26,
        initial_qp: 31,
        qp_min: 18,
        qp_max: 45,
        mad_qp_delta: 0,
        mad_threshold: 12,
        checkpoint_distance: 83,
        checkpoint_target: targets,
        checkpoint_error: errors,
        checkpoint_delta_qp: deltas,
        ..H264Config::default()
    };
    let mut regs = Registers::new();
    configure_h264(&mut regs, &cfg).expect("config");
    assert_eq!(regs.get(H8290_CHECKPOINT_DISTANCE_MB_0_DISABLED_0), 83);
    let target_fields = [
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
    let error_fields = [
        H8290_CHECKPOINT_WORD_ERROR_1_DIV4_32768,
        H8290_CHECKPOINT_WORD_ERROR_2_DIV4_32768,
        H8290_CHECKPOINT_WORD_ERROR_3_DIV4_32768,
        H8290_CHECKPOINT_WORD_ERROR_4_DIV4_32768,
        H8290_CHECKPOINT_WORD_ERROR_5_DIV4_32768,
        H8290_CHECKPOINT_WORD_ERROR_6_DIV4_32768,
    ];
    let delta_fields = [
        H8290_CHECKPOINT_DELTA_QP_1_8,
        H8290_CHECKPOINT_DELTA_QP_2_8,
        H8290_CHECKPOINT_DELTA_QP_3_8,
        H8290_CHECKPOINT_DELTA_QP_4_8,
        H8290_CHECKPOINT_DELTA_QP_5_8,
        H8290_CHECKPOINT_DELTA_QP_6_8,
        H8290_CHECKPOINT_DELTA_QP_7_8,
    ];
    for (i, field) in target_fields.into_iter().enumerate() {
        assert_eq!(regs.get(field), u32::from(targets[i]));
    }
    for (i, field) in error_fields.into_iter().enumerate() {
        assert_eq!(regs.get(field), u32::from(errors[i] as u16));
    }
    for (i, field) in delta_fields.into_iter().enumerate() {
        assert_eq!(regs.get(field), u32::from(deltas[i] as u8 & 0x0f));
    }
}

#[test]
fn test_h264_read_result_and_status_decode() {
    let mut regs = Registers::new();
    regs.set(
        H8290_STREAM_BUFFER_LIMIT_64BIT_ADDRESSES_OUTPUT_STREAM_SIZE_B,
        123_456,
    );
    regs.set(H8290_QP_SUM_DIV2_OUTPUT, 54_321);
    regs.set(H8290_RLC_CODEWORD_COUNT_DIV4_OUTPUT, 6_789);
    regs.set(H8290_MB_COUNT_OUTPUT, 920);
    regs.set(
        H8290_MACROBLOCK_COUNT_WITH_MAD_VALUE_UNDER_THRESHOLD_OUTPUT,
        34,
    );
    assert_eq!(
        regs.read_result(),
        RcResult {
            bits: 123_456,
            qp_sum_div2: 54_321,
            mb_count: 920,
            rlc_div4: 6_789,
            mad_under: 34,
        }
    );
    assert_eq!(status(0), H8290Status::Running);
    assert_eq!(status(0x8), H8290Status::BusError);
    assert_eq!(status(0x10), H8290Status::SwReset);
    assert_eq!(status(0x4), H8290Status::FrameReady);
    assert_eq!(status(0x20), H8290Status::BufferFull);
    assert_eq!(status(0x1c), H8290Status::BusError);
    assert_eq!(status(0x100), H8290Status::Running);
    assert_eq!(status(0x7), H8290Status::FrameReady);
}

#[test]
fn test_h264_field_metadata_and_masking() {
    assert_eq!(H8290_ENCODING_MODE.reg(), 14);
    assert_eq!(H8290_CHECKPOINT_DISTANCE_MB_0_DISABLED_0.reg(), 27);
    assert_eq!(H8290_ENCODING_MODE.extract(0x0000_0006), 3);
    assert_eq!(H8290_MAD_BASED_QP_ADJUSTMENT.mask(), 0xf000_0000);
    let mut regs = Registers::new();
    regs.set(H8290_ENCODING_MODE, 7);
    assert_eq!(regs.get(H8290_ENCODING_MODE), 3);
}
