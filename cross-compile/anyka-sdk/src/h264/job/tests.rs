use super::*;
use crate::h264::rc::{RcConfig, RcResult};
use crate::h264::registers::*;

const BASE_1280X720: &[u8] = &[
    0x00, 0x00, 0x00, 0x01, 0x67, 0x42, 0xe0, 0x1f, 0x8d, 0x68, 0x05, 0x00, 0x5b, 0xa0, 0x1e, 0x28,
    0x45, 0x40, 0x00, 0x00, 0x00, 0x01, 0x68, 0xce, 0x3c, 0x80,
];

const BASELINE_640X360: &[u8] = &[
    0x00, 0x00, 0x00, 0x01, 0x67, 0x42, 0xa0, 0x1e, 0x8d, 0x68, 0x0a, 0x02, 0xff, 0x96, 0x01, 0xe2,
    0x84, 0x54, 0x00, 0x00, 0x00, 0x01, 0x68, 0xce, 0x3c, 0x80,
];

const ROT90_VUI_360X640: &[u8] = &[
    0x00, 0x00, 0x00, 0x01, 0x67, 0x42, 0xe0, 0x1e, 0x8d, 0x68, 0x17, 0x05, 0x1c, 0xbe, 0x10, 0x00,
    0x00, 0x03, 0x00, 0x10, 0x00, 0x00, 0x03, 0x03, 0x28, 0xf1, 0x42, 0x2a, 0x00, 0x00, 0x00, 0x01,
    0x68, 0xce, 0x3c, 0x80,
];

fn cbr_rc_config() -> RcConfig {
    RcConfig {
        width: 1280,
        height: 720,
        bitrate: 2_000_000,
        fps_num: 25,
        fps_den: 1,
        gop_len: 50,
        frame_rc: true,
        cbr: true,
        ..RcConfig::default()
    }
}

fn small_rc_config() -> RcConfig {
    RcConfig {
        width: 640,
        height: 360,
        bitrate: 512_000,
        fps_num: 25,
        fps_den: 1,
        gop_len: 25,
        frame_rc: true,
        cbr: true,
        ..RcConfig::default()
    }
}

fn result(bits: u32, qp_sum_div2: u32, mb_count: u32, rlc_div4: u32, mad_under: u32) -> RcResult {
    RcResult {
        bits,
        qp_sum_div2,
        mb_count,
        rlc_div4,
        mad_under,
    }
}

fn default_encoder() -> H264Encoder {
    H264Encoder::new(EncoderConfig::default(), cbr_rc_config()).expect("encoder")
}

fn encoded_job(enc: &mut H264Encoder) -> FrameJob {
    enc.program_frame(0x2000_0000, 0x3000_0000, 460_800, 0x1000_0000)
        .expect("program")
}

#[test]
fn test_h264_encoder_layout_matches_reference() {
    let enc = default_encoder();
    assert_eq!(enc.frame_store_bytes(), 2_764_800);
    assert_eq!(enc.nal_offset(), 2_764_800);
    assert_eq!(enc.nal_bytes(), 248);
    assert_eq!(enc.cabac_offset(), 2_765_048);
    assert_eq!(enc.scratch_bytes(), 2_813_304);
}

#[test]
fn test_h264_encoder_rejects_bad_config_and_buffers() {
    let rc = cbr_rc_config();
    let bad_videos = [
        EncoderConfig {
            width: 0,
            ..EncoderConfig::default()
        },
        EncoderConfig {
            height: 0,
            ..EncoderConfig::default()
        },
        EncoderConfig {
            width: 641,
            ..EncoderConfig::default()
        },
        EncoderConfig {
            height: 721,
            ..EncoderConfig::default()
        },
        EncoderConfig {
            input_row_length: 1281,
            ..EncoderConfig::default()
        },
        EncoderConfig {
            input_row_length: 640,
            ..EncoderConfig::default()
        },
        EncoderConfig {
            input_row_length: 16_384,
            ..EncoderConfig::default()
        },
        EncoderConfig {
            pps_qp: 52,
            ..EncoderConfig::default()
        },
    ];
    for video in bad_videos {
        assert!(matches!(
            H264Encoder::new(video, rc),
            Err(EncoderError::InvalidConfig)
        ));
    }
    assert!(matches!(
        H264Encoder::new(
            EncoderConfig::default(),
            RcConfig {
                bitrate: 0,
                ..cbr_rc_config()
            }
        ),
        Err(EncoderError::RateControl(_))
    ));

    let mut enc = default_encoder();
    let bad_jobs = [
        (0, 0x3000_0000, 460_800, 0x1000_0000),
        (0x2000_0000, 0, 460_800, 0x1000_0000),
        (0x2000_0000, 0x3000_0001, 460_800, 0x1000_0000),
        (0x2000_0000, 0x3000_0000, 460_800, 0),
        (0x2000_0000, 0x3000_0000, 41, 0x1000_0000),
    ];
    for (src, dst, size, scratch) in bad_jobs {
        assert!(matches!(
            enc.program_frame(src, dst, size, scratch),
            Err(EncoderError::InvalidBuffer)
        ));
    }
    assert!(matches!(
        enc.finish_frame(&result(0, 0, 0, 0, 0)),
        Err(EncoderError::NoPendingFrame)
    ));
    assert!(matches!(
        enc.abort_frame(),
        Err(EncoderError::NoPendingFrame)
    ));
}

#[test]
fn test_h264_encoder_idr_then_p_frames() {
    let mut enc = default_encoder();
    let job = encoded_job(&mut enc);
    assert!(job.intra);
    assert_eq!(job.header(), BASE_1280X720);
    assert_eq!(job.header_len(), 26);
    assert_eq!(job.stream_offset, 24);
    assert_eq!(job.stream_bytes, 460_776);
    let regs = &job.registers;
    assert_eq!(regs.get(H8290_ENCODED_PICTURE_TYPE), 1);
    assert_eq!(regs.get(H8290_ENCODED_WIDTH), 80);
    assert_eq!(regs.get(H8290_ENCODED_HEIGHT), 45);
    assert_eq!(regs.get(H8290_INITIAL_QP), 34);
    assert_eq!(regs.get(H8290_MINIMUM_QP), 20);
    assert_eq!(regs.get(H8290_MAXIMUM_QP), 51);
    assert_eq!(regs.get(H8290_MAD_BASED_QP_ADJUSTMENT), 14);
    assert_eq!(regs.get(H8290_MAD_THRESHOLD_DIV256), 12);
    assert_eq!(regs.get(H8290_CHECKPOINT_DISTANCE_MB_0_DISABLED_0), 0);
    assert_eq!(regs.get(H8290_H_264_FRAME_NUM), 0);
    assert_eq!(regs.get(H8290_H_264_IDR_PICTURE_ID), 0);
    assert_eq!(
        regs.get(H8290_STREAM_HEADER_REMAINDER_BITS_MSB_MSB_ALIGNED),
        0x3c80_0000
    );
    assert_eq!(
        regs.get(H8290_STREAM_HEADER_REMAINDER_BITS_LSB_MSB_ALIGNED),
        0
    );
    assert_eq!(
        regs.get(H8290_STREAM_START_OFFSET_AMOUNT_OF_STRMHDRREM_BITS_0),
        16
    );
    assert_eq!(
        regs.get(H8290_BASE_ADDRESS_FOR_OUTPUT_STREAM_DATA),
        0x3000_0018
    );
    assert_eq!(
        regs.get(H8290_STREAM_BUFFER_LIMIT_64BIT_ADDRESSES_OUTPUT_STREAM_SIZE_B),
        57_597
    );
    assert_eq!(
        regs.get(H8290_BASE_ADDRESS_FOR_OUTPUT_CONTROL_DATA),
        0x102a_3000
    );
    assert_eq!(
        regs.get(H8290_BASE_ADDRESS_FOR_CABAC_CONTEXT_TABLES),
        0x102a_30f8
    );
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

    let done = enc
        .finish_frame(&result(300_000, 57_600, 3_600, 18_000, 100))
        .expect("finish IDR");
    assert_eq!(
        done,
        CompletedFrame {
            intra: true,
            bytes: 37_524
        }
    );

    let job = encoded_job(&mut enc);
    assert!(!job.intra);
    assert!(job.header().is_empty());
    assert_eq!(job.header_len(), 0);
    assert_eq!(job.stream_offset, 0);
    assert_eq!(job.stream_bytes, 460_800);
    let regs = &job.registers;
    assert_eq!(regs.get(H8290_ENCODED_PICTURE_TYPE), 0);
    assert_eq!(regs.get(H8290_INITIAL_QP), 36);
    assert_eq!(regs.get(H8290_H_264_FRAME_NUM), 1);
    assert_eq!(regs.get(H8290_H_264_IDR_PICTURE_ID), 1);
    assert_eq!(
        regs.get(H8290_STREAM_HEADER_REMAINDER_BITS_MSB_MSB_ALIGNED),
        0
    );
    assert_eq!(
        regs.get(H8290_STREAM_HEADER_REMAINDER_BITS_LSB_MSB_ALIGNED),
        0
    );
    assert_eq!(
        regs.get(H8290_STREAM_START_OFFSET_AMOUNT_OF_STRMHDRREM_BITS_0),
        0
    );
    assert_eq!(
        regs.get(H8290_STREAM_BUFFER_LIMIT_64BIT_ADDRESSES_OUTPUT_STREAM_SIZE_B),
        57_600
    );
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
    let done = enc
        .finish_frame(&result(50_000, 54_000, 3_600, 8_000, 600))
        .expect("finish P");
    assert_eq!(
        done,
        CompletedFrame {
            intra: false,
            bytes: 6_250
        }
    );

    let job = encoded_job(&mut enc);
    assert!(!job.intra);
    assert_eq!(job.registers.get(H8290_INITIAL_QP), 37);
    assert_eq!(job.registers.get(H8290_H_264_FRAME_NUM), 2);
    assert_eq!(job.registers.get(H8290_H_264_IDR_PICTURE_ID), 1);
}

#[test]
fn test_h264_encoder_rotation_vui_and_layout() {
    let video = EncoderConfig {
        width: 640,
        height: 360,
        rotation: Rotation::Clockwise90,
        vui_frame_rate: true,
        ..EncoderConfig::default()
    };
    let mut enc = H264Encoder::new(video, small_rc_config()).expect("encoder");
    assert_eq!(enc.frame_store_bytes(), 706_560);
    assert_eq!(enc.nal_offset(), 706_560);
    assert_eq!(enc.nal_bytes(), 224);
    assert_eq!(enc.cabac_offset(), 706_784);
    assert_eq!(enc.scratch_bytes(), 755_040);

    let job = encoded_job(&mut enc);
    assert_eq!(job.header(), ROT90_VUI_360X640);
    assert_eq!(job.header_len(), 36);
    assert_eq!(job.stream_offset, 32);
    assert_eq!(job.stream_bytes, 460_768);
    let regs = &job.registers;
    assert_eq!(regs.get(H8290_ENCODED_WIDTH), 40);
    assert_eq!(regs.get(H8290_ENCODED_HEIGHT), 23);
    assert_eq!(regs.get(H8290_INPUT_IMAGE_ROTATION), 1);
    assert_eq!(regs.get(H8290_INPUT_LUMINANCE_ROW_LENGTH), 640);
    assert_eq!(regs.get(H8290_OVERFILL_PIXELS_ON_BOTTOM_EDGE_OF_IMAGE), 8);
    assert_eq!(regs.get(H8290_INTRA_AREA_LEFT_MB_COLUMN_INSIDE_AREA_0), 23);
    assert_eq!(regs.get(H8290_INTRA_AREA_TOP_MB_ROW_INSIDE_AREA_0), 40);
    assert_eq!(regs.get(H8290_2ND_ROI_AREA_LEFT_MB_COLUMN_INSIDE_AREA), 23);
    assert_eq!(
        regs.get(H8290_STREAM_HEADER_REMAINDER_BITS_MSB_MSB_ALIGNED),
        0x68ce_3c80
    );
    assert_eq!(
        regs.get(H8290_STREAM_START_OFFSET_AMOUNT_OF_STRMHDRREM_BITS_0),
        32
    );
    assert_eq!(
        regs.get(H8290_BASE_ADDRESS_FOR_RECONSTRUCTED_LUMA),
        0x1003_9800
    );
    assert_eq!(
        regs.get(H8290_BASE_ADDRESS_FOR_REFERENCE_CHROMA),
        0x1007_3000
    );
    assert_eq!(
        regs.get(H8290_BASE_ADDRESS_FOR_RECONSTRUCTED_CHROMA),
        0x1008_fc00
    );
    assert_eq!(
        regs.get(H8290_BASE_ADDRESS_FOR_OUTPUT_CONTROL_DATA),
        0x100a_c800
    );
    assert_eq!(
        regs.get(H8290_BASE_ADDRESS_FOR_CABAC_CONTEXT_TABLES),
        0x100a_c8e0
    );
    assert_eq!(
        regs.get(H8290_STREAM_BUFFER_LIMIT_64BIT_ADDRESSES_OUTPUT_STREAM_SIZE_B),
        57_596
    );
}

#[test]
fn test_h264_encoder_baseline_profile_header() {
    let video = EncoderConfig {
        width: 640,
        height: 360,
        profile: H264Profile::Baseline,
        ..EncoderConfig::default()
    };
    let mut enc = H264Encoder::new(video, small_rc_config()).expect("encoder");
    let job = encoded_job(&mut enc);
    assert_eq!(job.header(), BASELINE_640X360);
    assert_eq!(job.stream_offset, 24);
    assert_eq!(
        job.registers
            .get(H8290_STREAM_HEADER_REMAINDER_BITS_MSB_MSB_ALIGNED),
        0x3c80_0000
    );
}

#[test]
fn test_h264_encoder_abort_and_forced_intra() {
    let mut enc = default_encoder();
    let _first = encoded_job(&mut enc);
    assert!(matches!(
        enc.program_frame(0x2000_0000, 0x3000_0000, 460_800, 0x1000_0000),
        Err(EncoderError::FramePending)
    ));
    enc.abort_frame().expect("abort");
    assert!(matches!(
        enc.finish_frame(&result(0, 0, 0, 0, 0)),
        Err(EncoderError::NoPendingFrame)
    ));
    assert!(matches!(
        enc.abort_frame(),
        Err(EncoderError::NoPendingFrame)
    ));

    let second = encoded_job(&mut enc);
    assert!(second.intra);
    assert_eq!(second.registers.get(H8290_H_264_FRAME_NUM), 0);
    assert_eq!(second.registers.get(H8290_INITIAL_QP), 34);
    enc.finish_frame(&result(300_000, 57_600, 3_600, 18_000, 100))
        .expect("finish second");

    enc.request_intra();
    let forced = encoded_job(&mut enc);
    assert!(forced.intra);
    assert_eq!(forced.registers.get(H8290_H_264_FRAME_NUM), 0);
    assert_eq!(forced.registers.get(H8290_H_264_IDR_PICTURE_ID), 1);
    enc.finish_frame(&result(200_000, 57_600, 3_600, 15_000, 100))
        .expect("finish forced");

    let next = encoded_job(&mut enc);
    assert!(!next.intra);
    assert!(next.header().is_empty());
}

#[test]
fn test_h264_encoder_overflow_raises_qp_until_frames_fit() {
    let mut enc = default_encoder();
    let mut qps = Vec::new();
    for _ in 0..6 {
        let job = encoded_job(&mut enc);
        assert!(job.intra);
        qps.push(job.registers.get(H8290_INITIAL_QP));
        enc.overflow_frame().expect("overflow");
    }
    assert_eq!(qps, [34, 38, 42, 46, 50, 51]);
    assert!(matches!(
        enc.overflow_frame(),
        Err(EncoderError::NoPendingFrame)
    ));

    // A plain abort says nothing about size, so it leaves the QP alone.
    let mut enc = default_encoder();
    encoded_job(&mut enc);
    enc.abort_frame().expect("abort");
    assert_eq!(encoded_job(&mut enc).registers.get(H8290_INITIAL_QP), 34);
}

#[test]
fn test_h264_encoder_overflow_penalty_decays() {
    let rc = RcConfig {
        gop_len: 1,
        frame_rc: false,
        ..cbr_rc_config()
    };
    let mut enc = H264Encoder::new(EncoderConfig::default(), rc).expect("encoder");
    encoded_job(&mut enc);
    enc.overflow_frame().expect("overflow");
    let mut qps = Vec::new();
    for _ in 0..6 {
        qps.push(encoded_job(&mut enc).registers.get(H8290_INITIAL_QP));
        enc.finish_frame(&result(300_000, 57_600, 3_600, 18_000, 100))
            .expect("finish");
    }
    assert_eq!(qps, [34, 33, 32, 31, 30, 30]);
}

#[test]
fn test_h264_encoder_level_covers_stream() {
    let level = |width, height, level_idc, fps_num, bitrate| {
        let video = EncoderConfig {
            width,
            height,
            level_idc,
            ..EncoderConfig::default()
        };
        let rc = RcConfig {
            fps_num,
            bitrate,
            ..cbr_rc_config()
        };
        H264Encoder::new(video, rc).map(|mut enc| encoded_job(&mut enc).header()[7])
    };
    for (width, height, requested, fps, bitrate, expected) in [
        (640, 360, 0, 25, 512_000, 30),
        (1280, 720, 0, 30, 2_000_000, 31),
        (1280, 720, 0, 31, 2_000_000, 32),
        (1280, 720, 0, 25, 15_000_000, 32),
        (1280, 1024, 0, 25, 2_000_000, 32),
        (1280, 720, 40, 25, 2_000_000, 40),
        (320, 240, 13, 25, 512_000, 13),
    ] {
        let actual = level(width, height, requested, fps, bitrate).expect("level fits");
        assert_eq!(actual, expected, "{width}x{height}@{fps} {bitrate}");
    }
    for (requested, fps, bitrate) in [
        (30, 25, 2_000_000),
        (31, 31, 2_000_000),
        (31, 25, 15_000_000),
        (33, 25, 2_000_000),
        (0, 1_000, 2_000_000),
    ] {
        assert!(matches!(
            level(1280, 720, requested, fps, bitrate),
            Err(EncoderError::InvalidConfig)
        ));
    }

    let video = EncoderConfig {
        level_idc: 31,
        ..EncoderConfig::default()
    };
    let mut enc = H264Encoder::new(video, cbr_rc_config()).expect("encoder");
    assert!(matches!(
        enc.reconfigure(RcConfig {
            fps_num: 60,
            ..cbr_rc_config()
        }),
        Err(EncoderError::InvalidConfig)
    ));
}

#[test]
fn test_h264_encoder_reconfigure_takes_effect_next_frame() {
    let mut enc = default_encoder();
    let job = encoded_job(&mut enc);
    assert_eq!(job.registers.get(H8290_INITIAL_QP), 34);
    enc.finish_frame(&result(300_000, 57_600, 3_600, 18_000, 100))
        .expect("finish");

    let mut new_rc = cbr_rc_config();
    new_rc.qp_min = 40;
    new_rc.qp_max = 40;
    enc.reconfigure(new_rc).expect("reconfigure");
    let job = encoded_job(&mut enc);
    assert!(!job.intra);
    assert_eq!(job.registers.get(H8290_INITIAL_QP), 40);
    assert_eq!(job.registers.get(H8290_MINIMUM_QP), 40);
    assert_eq!(job.registers.get(H8290_MAXIMUM_QP), 40);

    assert!(matches!(
        enc.reconfigure(RcConfig {
            bitrate: 0,
            ..cbr_rc_config()
        }),
        Err(EncoderError::RateControl(_))
    ));
}
