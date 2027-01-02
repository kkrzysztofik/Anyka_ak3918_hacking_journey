use super::*;
use crate::osd::OsdChannel;
use crate::sys::isp::{
    AK_ISP_USER_CID_SET_MAIN_CHANNEL_OSD_CONTEXT_ATTR,
    AK_ISP_USER_CID_SET_MAIN_CHANNEL_OSD_MEM_ATTR, AK_ISP_USER_CID_SET_OSD_COLOR_TABLE_ATTR,
    AK_ISP_USER_CID_SET_SUB_CHANNEL_OSD_CONTEXT_ATTR, AK_ISP_USER_CID_SET_SUB_CHANNEL_OSD_MEM_ATTR,
};

fn assert_tail_zeroed(param: &IspUserParam, used: usize) {
    assert!(param.data[used..].iter().all(|byte| *byte == 0));
}

#[test]
fn test_color_table_encodes_cid_and_little_endian_words() {
    let param = color_table(&DEFAULT_COLOR_TABLE);
    assert_eq!(param.id, AK_ISP_USER_CID_SET_OSD_COLOR_TABLE_ATTR);
    assert_eq!(param.data[0..4], 0x00_0000u32.to_le_bytes());
    assert_eq!(param.data[4..8], 0xff_7f7fu32.to_le_bytes());
    assert_eq!(param.data[60..64], 0x00_8080u32.to_le_bytes());
    assert_tail_zeroed(&param, 64);
}

#[test]
fn test_osd_mem_encodes_address_and_double_size() {
    let main = osd_mem(OsdChannel::Main, 0x8100_0000, 1280 * 720);
    assert_eq!(main.id, AK_ISP_USER_CID_SET_MAIN_CHANNEL_OSD_MEM_ATTR);
    assert_eq!(main.data[0..4], 0x8100_0000u32.to_le_bytes());
    assert_eq!(main.data[4..8], (1280u32 * 720).to_le_bytes());
    assert_tail_zeroed(&main, 8);
    let sub = osd_mem(OsdChannel::Sub, 0x8200_0000, 640 * 360);
    assert_eq!(sub.id, AK_ISP_USER_CID_SET_SUB_CHANNEL_OSD_MEM_ATTR);
    assert_eq!(sub.data[0..4], 0x8200_0000u32.to_le_bytes());
    assert_eq!(sub.data[4..8], (640u32 * 360).to_le_bytes());
    assert_tail_zeroed(&sub, 8);
}

#[test]
fn test_osd_context_encodes_canvas_geometry_and_enable() {
    let main = osd_context(OsdChannel::Main, 0x8100_0000, 1024, 720, 16, 32, 12, 1);
    assert_eq!(main.id, AK_ISP_USER_CID_SET_MAIN_CHANNEL_OSD_CONTEXT_ATTR);
    assert_eq!(main.data[0..4], 0x8100_0000u32.to_le_bytes());
    assert_eq!(main.data[4..8], 1024u32.to_le_bytes());
    assert_eq!(main.data[8..12], 720u32.to_le_bytes());
    assert_eq!(main.data[12..14], 16u16.to_le_bytes());
    assert_eq!(main.data[14..16], 32u16.to_le_bytes());
    assert_eq!(main.data[16..18], 12u16.to_le_bytes());
    assert_eq!(main.data[18..20], 1u16.to_le_bytes());
    assert_tail_zeroed(&main, 20);
    let sub = osd_context(OsdChannel::Sub, 0x8200_0000, 640, 360, 0, 0, 12, 0);
    assert_eq!(sub.id, AK_ISP_USER_CID_SET_SUB_CHANNEL_OSD_CONTEXT_ATTR);
    assert_eq!(sub.data[18..20], 0u16.to_le_bytes());
}

#[test]
fn test_osd_disabled_zeroes_context_payload() {
    let main = osd_disabled(OsdChannel::Main);
    assert_eq!(main.id, AK_ISP_USER_CID_SET_MAIN_CHANNEL_OSD_CONTEXT_ATTR);
    assert!(main.data.iter().all(|byte| *byte == 0));
    let sub = osd_disabled(OsdChannel::Sub);
    assert_eq!(sub.id, AK_ISP_USER_CID_SET_SUB_CHANNEL_OSD_CONTEXT_ATTR);
    assert!(sub.data.iter().all(|byte| *byte == 0));
}
