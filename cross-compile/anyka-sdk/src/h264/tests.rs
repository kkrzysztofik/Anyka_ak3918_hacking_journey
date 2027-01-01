use super::*;

const BASE_1280X720: &[u8] = &[
    0x00, 0x00, 0x00, 0x01, 0x67, 0x42, 0xe0, 0x1e, 0x8d, 0x68, 0x05, 0x00, 0x5b, 0xa0, 0x1e, 0x28,
    0x45, 0x40, 0x00, 0x00, 0x00, 0x01, 0x68, 0xce, 0x3c, 0x80,
];

const BASE_640X360: &[u8] = &[
    0x00, 0x00, 0x00, 0x01, 0x67, 0x42, 0xe0, 0x1e, 0x8d, 0x68, 0x0a, 0x02, 0xff, 0x96, 0x01, 0xe2,
    0x84, 0x54, 0x00, 0x00, 0x00, 0x01, 0x68, 0xce, 0x3c, 0x80,
];

const HIGH_640X360_ROT90_VUI: &[u8] = &[
    0x00, 0x00, 0x00, 0x01, 0x67, 0x64, 0x00, 0x1e, 0xac, 0x1a, 0xd0, 0x14, 0x05, 0xff, 0x2c, 0x20,
    0x00, 0x00, 0x03, 0x00, 0x20, 0x00, 0x00, 0x07, 0x91, 0xe2, 0x84, 0x54, 0x00, 0x00, 0x00, 0x01,
    0x68, 0xee, 0x3c, 0xb0,
];

const PPS_DEFAULT_RBSP: &[u8] = &[0xce, 0x3c, 0x80];

#[test]
fn test_h264_ue_se_bitwriter_matches_reference() {
    let mut buf = [0u8; 8];
    let mut writer = BitWriter::new(&mut buf);
    for value in [0, 1, 2, 3] {
        writer.ue(value);
    }
    for value in [0, -1, 1] {
        writer.se(value);
    }
    writer.rbsp_trailing();
    assert_eq!(writer.len(), 3);
    assert!(!writer.overflowed());
    assert_eq!(&buf[..3], &[0xa6, 0x4b, 0x50]);
}

#[test]
fn test_h264_bitwriter_put_bits_and_overflow() {
    let mut buf = [0u8; 4];
    let mut writer = BitWriter::new(&mut buf);
    writer.put1(true);
    writer.put1(false);
    writer.put1(true);
    writer.put1(true);
    assert_eq!(writer.len(), 1);
    assert_eq!(buf[0], 0xb0);

    let mut overflow = BitWriter::new(&mut buf);
    overflow.put(0, 0);
    assert!(overflow.overflowed());
    assert_eq!(overflow.len(), 0);
}

#[test]
fn test_h264_rbsp_trailing_terminates_after_overflow() {
    let mut buf = [0u8; 4];
    let mut writer = BitWriter::new(&mut buf);
    writer.put(1, 1);
    writer.put(32, 0);
    writer.rbsp_trailing();
    assert!(writer.overflowed());
    assert_eq!(writer.len(), 0);
}

#[test]
fn test_h264_escape_rbsp_inserts_emulation_prevention() {
    let mut out = [0u8; 16];
    let n = escape_rbsp(&[0, 0, 0, 0], &mut out).expect("escape should fit");
    assert_eq!(&out[..n], &[0, 0, 3, 0, 0]);
    let n = escape_rbsp(&[0, 0, 1], &mut out).expect("escape should fit");
    assert_eq!(&out[..n], &[0, 0, 3, 1]);
    let n = escape_rbsp(&[0xff, 0, 0], &mut out).expect("escape should fit");
    assert_eq!(&out[..n], &[0xff, 0, 0]);
}

#[test]
fn test_h264_nal_adds_start_code_and_header() {
    let mut out = [0u8; 16];
    let n = nal(&mut out, 3, NAL_SPS, &[0, 0, 0]).expect("NAL should fit");
    assert_eq!(&out[..n], &[0, 0, 0, 1, 0x67, 0, 0, 3, 0]);
    assert_eq!(
        nal(&mut out[..4], 3, NAL_SPS, &[1]).unwrap_err(),
        H264Error::BufferTooSmall
    );
}

#[test]
fn test_h264_baseline_1280x720_headers_match_reference() {
    let mut sps = Sps::default();
    sps.set_geometry(1280, 720, Rotation::None)
        .expect("geometry");
    let pps = Pps::default();
    let mut out = [0u8; 256];
    let n = write_headers(&mut out, &sps, &pps).expect("headers");
    assert_eq!(&out[..n], BASE_1280X720);
    assert_eq!(hdr_remainder(&out[..n]), (16, 0x3c80_0000, 0));
}

#[test]
fn test_h264_baseline_640x360_headers_match_reference() {
    let mut sps = Sps::default();
    sps.set_geometry(640, 360, Rotation::None)
        .expect("geometry");
    let pps = Pps::default();
    let mut out = [0u8; 256];
    let n = write_headers(&mut out, &sps, &pps).expect("headers");
    assert_eq!(&out[..n], BASE_640X360);
    assert!(sps.crop);
    assert_eq!(
        (sps.crop_left, sps.crop_right, sps.crop_top, sps.crop_bottom),
        (0, 0, 0, 4)
    );
}

#[test]
fn test_h264_high_profile_rotation_vui_headers_match_reference() {
    let mut sps = Sps {
        profile_idc: 100,
        constraint_set0: false,
        constraint_set1: false,
        constraint_set2: false,
        ..Default::default()
    };
    sps.vui.time_scale = 60;
    sps.vui.num_units_in_tick = 1;
    sps.vui.fixed_frame_rate = true;
    sps.set_geometry(640, 360, Rotation::Clockwise90)
        .expect("geometry");
    let pps = Pps {
        entropy_coding_mode: true,
        transform_8x8: true,
        ..Default::default()
    };
    let mut out = [0u8; 256];
    let n = write_headers(&mut out, &sps, &pps).expect("headers");
    assert_eq!(&out[..n], HIGH_640X360_ROT90_VUI);
    assert_eq!(hdr_remainder(&out[..n]), (32, 0x68ee_3cb0, 0));
}

#[test]
fn test_h264_pps_default_rbsp_matches_reference() {
    let pps = Pps::default();
    let mut rbsp = [0u8; 64];
    let mut writer = BitWriter::new(&mut rbsp);
    write_pps(&mut writer, &pps).expect("PPS");
    let n = writer.len();
    assert_eq!(&rbsp[..n], PPS_DEFAULT_RBSP);
}

#[test]
fn test_h264_sps_geometry_sets_crop_for_padded_and_rotated_picture() {
    let mut sps = Sps::default();
    sps.set_geometry(1280, 720, Rotation::None)
        .expect("geometry");
    assert!(!sps.crop);

    sps.set_geometry(648, 360, Rotation::None)
        .expect("geometry");
    assert_eq!((sps.crop_right, sps.crop_bottom), (4, 4));
    sps.set_geometry(648, 360, Rotation::Clockwise90)
        .expect("geometry");
    assert_eq!((sps.crop_left, sps.crop_bottom), (4, 4));
    sps.set_geometry(648, 360, Rotation::Clockwise270)
        .expect("geometry");
    assert_eq!((sps.crop_right, sps.crop_top), (4, 4));

    assert_eq!(
        sps.set_geometry(641, 360, Rotation::None).unwrap_err(),
        H264Error::InvalidGeometry
    );
    assert_eq!(
        sps.set_geometry(0, 360, Rotation::None).unwrap_err(),
        H264Error::InvalidGeometry
    );
    assert_eq!(
        sps.set_geometry(16386, 360, Rotation::None).unwrap_err(),
        H264Error::InvalidGeometry
    );
}

#[test]
fn test_h264_write_headers_rejects_unsupported_syntax() {
    let mut sps = Sps {
        pic_order_cnt_type: 0,
        ..Default::default()
    };
    sps.set_geometry(640, 360, Rotation::None)
        .expect("geometry");
    let pps = Pps::default();
    let mut out = [0u8; 256];
    assert_eq!(
        write_headers(&mut out, &sps, &pps).unwrap_err(),
        H264Error::UnsupportedSyntax
    );

    let mut sps = Sps::default();
    sps.set_geometry(640, 360, Rotation::None)
        .expect("geometry");
    let pps = Pps {
        num_slice_groups_minus1: 1,
        ..Default::default()
    };
    assert_eq!(
        write_headers(&mut out, &sps, &pps).unwrap_err(),
        H264Error::UnsupportedSyntax
    );
}

#[test]
fn test_h264_write_headers_rejects_small_output_buffer() {
    let mut sps = Sps::default();
    sps.set_geometry(640, 360, Rotation::None)
        .expect("geometry");
    let pps = Pps::default();
    let mut out = [0u8; 10];
    assert_eq!(
        write_headers(&mut out, &sps, &pps).unwrap_err(),
        H264Error::BufferTooSmall
    );
}

#[test]
fn test_h264_hdr_remainder_handles_partial_words() {
    assert_eq!(
        hdr_remainder(&[1, 2, 3, 4, 5]),
        (40, 0x0102_0304, 0x0500_0000)
    );
    assert_eq!(hdr_remainder(&[0; 8]), (0, 0, 0));
    assert_eq!(
        hdr_remainder(&[0, 0, 0, 0, 0, 0, 0, 0, 0xab, 0xcd]),
        (16, 0xabcd_0000, 0)
    );
}
