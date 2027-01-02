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

#[test]
fn test_flip_mirror_command_and_layout_are_pinned() {
    // _IOW('I', 121, int) — AK_ISP_SET_FLIP_MIRROR in ak_isp_char.h.
    assert_eq!(AK_ISP_SET_FLIP_MIRROR, 0x4004_4979);
    assert_eq!(size_of::<IspFlipMirror>(), 8);
    assert_eq!(offset_of!(IspFlipMirror, flip_en), 0);
    assert_eq!(offset_of!(IspFlipMirror, mirror_en), 4);
}
