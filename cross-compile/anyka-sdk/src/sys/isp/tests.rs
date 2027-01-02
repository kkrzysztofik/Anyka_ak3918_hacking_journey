use super::*;
use std::mem::{offset_of, size_of};
use std::path::Path;

// Layout and commands were cross-checked against the ARM vendor headers;
// this test pins the transcription against accidental edits.
#[test]
fn test_isp_device_layout_and_commands_are_pinned() {
    assert_eq!(size_of::<Isp3dNrRef>(), 24);
    assert_eq!(offset_of!(Isp3dNrRef, y_addr), 0);
    assert_eq!(offset_of!(Isp3dNrRef, y_size), 4);
    assert_eq!(offset_of!(Isp3dNrRef, u_addr), 8);
    assert_eq!(offset_of!(Isp3dNrRef, u_size), 12);
    assert_eq!(offset_of!(Isp3dNrRef, v_addr), 16);
    assert_eq!(offset_of!(Isp3dNrRef, v_size), 20);
    assert_eq!(AK_ISP_SET_3D_NR_REF, 0x4004_4967);
    assert_eq!(AK_ISP_INIT_SENSOR_DEV, 0x4004_4969);
    assert_eq!(size_of::<SensorInitPara>(), 8);
    assert_eq!(offset_of!(SensorInitPara, num), 0);
    assert_eq!(offset_of!(SensorInitPara, _pad), 2);
    assert_eq!(offset_of!(SensorInitPara, reg_info), 4);
}

#[test]
fn test_isp_device_open_reports_missing_path() {
    match IspDevice::open_path(Path::new("/does/not/exist")) {
        Err(_) => {}
        Ok(_) => panic!("open unexpectedly succeeded"),
    }
}

// The OSD user-parameter commands and payload were transcribed from
// cross-compile/vendor-daemon/include/ak_isp_char.h; pin them here.
#[test]
fn test_isp_user_param_constants_match_vendor_headers() {
    assert_eq!(AK_ISP_SET_USER_PARAMS, 0x4004_496d);
    assert_eq!(AK_ISP_USER_CID_SET_OSD_COLOR_TABLE_ATTR, 0x4005_490a);
    assert_eq!(
        AK_ISP_USER_CID_SET_MAIN_CHANNEL_OSD_CONTEXT_ATTR,
        0x4005_490b
    );
    assert_eq!(
        AK_ISP_USER_CID_SET_SUB_CHANNEL_OSD_CONTEXT_ATTR,
        0x4005_490c
    );
    assert_eq!(AK_ISP_USER_CID_SET_MAIN_CHANNEL_OSD_MEM_ATTR, 0x4005_490d);
    assert_eq!(AK_ISP_USER_CID_SET_SUB_CHANNEL_OSD_MEM_ATTR, 0x4005_490e);
}

#[test]
fn test_isp_user_param_is_132_bytes() {
    assert_eq!(size_of::<IspUserParam>(), 132);
    assert_eq!(offset_of!(IspUserParam, id), 0);
    assert_eq!(offset_of!(IspUserParam, data), 4);
    let param = IspUserParam {
        id: AK_ISP_USER_CID_SET_OSD_COLOR_TABLE_ATTR,
        data: [0; 128],
    };
    assert_eq!(param.id, 0x4005_490a);
}

// The daemon-facing control commands and attribute structs were transcribed
// from cross-compile/vendor-daemon/include/ak_isp_char.h and ak_isp_drv.h;
// pin them against accidental edits.
#[test]
fn test_isp_control_constants_match_vendor_headers() {
    assert_eq!(AK_ISP_SET_MISC_ATTR, 0x4004_496e);
    assert_eq!(AK_ISP_VP_GET_BLC, 0x8004_4901);
    assert_eq!(AK_ISP_VP_SET_BLC, 0x4004_4902);
    assert_eq!(AK_ISP_GET_WDR, 0x8004_491c);
    assert_eq!(AK_ISP_SET_WDR, 0x4004_491b);
    assert_eq!(AK_ISP_GET_SHARP, 0x8004_4926);
    assert_eq!(AK_ISP_SET_SHARP, 0x4004_4925);
    assert_eq!(AK_ISP_SET_YUV_EFFECT, 0x4004_4941);
    assert_eq!(AK_ISP_GET_YUV_EFFECT, 0x8004_4942);
    assert_eq!(AK_ISP_GET_FRAME_RATE, 0x8004_494f);
    assert_eq!(AK_ISP_SET_AE, 0x4004_4950);
    assert_eq!(AK_ISP_GET_AE, 0x8004_4951);
    assert_eq!(AK_ISP_GET_AE_RUN_INFO, 0x8004_4952);
    assert_eq!(AK_ISP_SET_WB_TYPE, 0x4004_4953);
    assert_eq!(AK_ISP_GET_WB_TYPE, 0x8004_4954);
    assert_eq!(AK_ISP_GET_AWB_STAT_INFO, 0x8004_4959);
    assert_eq!(AK_ISP_SET_MWB, 0x4004_4963);
    assert_eq!(AK_ISP_GET_MWB, 0x8004_4964);
    assert_eq!(AK_ISP_SET_SENSOR_FPS, 0x4004_497a);
    assert_eq!(AK_ISP_GET_SENSOR_FPS, 0x8004_497b);
}

#[test]
fn test_isp_control_struct_layouts_are_pinned() {
    assert_eq!(size_of::<IspBlc>(), 18);
    assert_eq!(offset_of!(IspBlc, black_level_enable), 0);
    assert_eq!(offset_of!(IspBlc, bl_r_a), 2);
    assert_eq!(offset_of!(IspBlc, bl_b_a), 8);
    assert_eq!(offset_of!(IspBlc, bl_r_offset), 10);
    assert_eq!(offset_of!(IspBlc, bl_b_offset), 16);
    assert_eq!(size_of::<IspBlcAttr>(), 182);
    assert_eq!(offset_of!(IspBlcAttr, blc_mode), 0);
    assert_eq!(offset_of!(IspBlcAttr, m_blc), 2);
    assert_eq!(offset_of!(IspBlcAttr, linkage_blc), 20);
    assert_eq!(size_of::<IspMwbAttr>(), 12);
    assert_eq!(offset_of!(IspMwbAttr, r_gain), 0);
    assert_eq!(offset_of!(IspMwbAttr, g_gain), 2);
    assert_eq!(offset_of!(IspMwbAttr, b_gain), 4);
    assert_eq!(offset_of!(IspMwbAttr, r_offset), 6);
    assert_eq!(offset_of!(IspMwbAttr, b_offset), 10);
    assert_eq!(size_of::<IspWbType>(), 2);
    assert_eq!(offset_of!(IspWbType, wb_type), 0);
    assert_eq!(size_of::<IspEffectAttr>(), 10);
    assert_eq!(offset_of!(IspEffectAttr, y_a), 0);
    assert_eq!(offset_of!(IspEffectAttr, y_b), 2);
    assert_eq!(offset_of!(IspEffectAttr, uv_a), 4);
    assert_eq!(offset_of!(IspEffectAttr, uv_b), 6);
    assert_eq!(offset_of!(IspEffectAttr, dark_margin_en), 8);
    assert_eq!(size_of::<IspAeAttr>(), 204);
    assert_eq!(offset_of!(IspAeAttr, exp_time_max), 0);
    assert_eq!(offset_of!(IspAeAttr, exp_time_min), 4);
    assert_eq!(offset_of!(IspAeAttr, a_gain_max), 24);
    assert_eq!(offset_of!(IspAeAttr, exp_step), 32);
    assert_eq!(offset_of!(IspAeAttr, target_lumiance), 40);
    assert_eq!(offset_of!(IspAeAttr, envi_gain_range), 44);
    assert_eq!(offset_of!(IspAeAttr, hist_weight), 124);
    assert_eq!(offset_of!(IspAeAttr, oe_suppress_en), 188);
    assert_eq!(offset_of!(IspAeAttr, oe_rate_min), 200);
    assert_eq!(size_of::<IspAeRunInfo>(), 36);
    assert_eq!(offset_of!(IspAeRunInfo, avg_lumi), 0);
    assert_eq!(offset_of!(IspAeRunInfo, darked), 2);
    assert_eq!(offset_of!(IspAeRunInfo, _pad), 3);
    assert_eq!(offset_of!(IspAeRunInfo, a_gain), 4);
    assert_eq!(offset_of!(IspAeRunInfo, exp_time), 16);
    assert_eq!(offset_of!(IspAeRunInfo, exp_time_step), 32);
    assert_eq!(size_of::<IspFrameRateAttr>(), 24);
    assert_eq!(offset_of!(IspFrameRateAttr, hight_light_frame_rate), 0);
    assert_eq!(offset_of!(IspFrameRateAttr, hight_light_max_exp_time), 4);
    assert_eq!(offset_of!(IspFrameRateAttr, low_light_frame_rate), 12);
    assert_eq!(offset_of!(IspFrameRateAttr, low_light_max_exp_time), 16);
}

#[test]
fn test_isp_attr_bytes_round_trip() {
    let attr = IspMwbAttr {
        r_gain: 7,
        g_gain: 512,
        b_gain: 9,
        r_offset: -3,
        g_offset: 0,
        b_offset: 5,
    };
    let bytes = attr_to_bytes(&attr);
    assert_eq!(bytes.len(), 12);
    assert_eq!(
        attr_from_bytes::<IspMwbAttr>(&bytes).expect("round trip"),
        attr
    );
    assert!(attr_from_bytes::<IspMwbAttr>(&bytes[..11]).is_err());
}

#[test]
fn test_flip_mirror_command_and_layout_are_pinned() {
    // _IOW('I', 121, int) — AK_ISP_SET_FLIP_MIRROR in ak_isp_char.h.
    assert_eq!(AK_ISP_SET_FLIP_MIRROR, 0x4004_4979);
    assert_eq!(size_of::<IspFlipMirror>(), 8);
    assert_eq!(offset_of!(IspFlipMirror, flip_en), 0);
    assert_eq!(offset_of!(IspFlipMirror, mirror_en), 4);
}
