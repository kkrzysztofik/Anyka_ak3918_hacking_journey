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
