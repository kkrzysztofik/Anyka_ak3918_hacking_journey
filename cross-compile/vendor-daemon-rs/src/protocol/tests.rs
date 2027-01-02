//! Tests pinning the C `protocol.h` constants, command classification, and
//! request/response/frame-notification framing.

use super::*;

#[test]
fn test_command_ids_pinned_to_c_protocol_header() {
    // Video input
    assert_eq!(CMD_VI_MATCH_SENSOR, 1);
    assert_eq!(CMD_VI_OPEN, 2);
    assert_eq!(CMD_VI_CLOSE, 3);
    assert_eq!(CMD_VI_GET_SENSOR_RESOLUTION, 4);
    assert_eq!(CMD_VI_SET_CHANNEL_ATTR, 5);
    assert_eq!(CMD_VI_CAPTURE_ON, 6);
    assert_eq!(CMD_VI_CAPTURE_OFF, 7);
    // VPSS
    assert_eq!(CMD_VPSS_INIT, 8);
    assert_eq!(CMD_VPSS_DESTROY, 9);
    // Video encoder
    assert_eq!(CMD_VENC_SET_CFG_PATH, 10);
    assert_eq!(CMD_VENC_OPEN, 11);
    assert_eq!(CMD_VENC_CLOSE, 12);
    assert_eq!(CMD_VENC_SET_RC, 13);
    assert_eq!(CMD_VENC_SET_IFRAME, 14);
    assert_eq!(CMD_VENC_REQUEST_STREAM, 15);
    assert_eq!(CMD_VENC_GET_STREAM, 16);
    assert_eq!(CMD_VENC_RELEASE_STREAM, 17);
    assert_eq!(CMD_VENC_CANCEL_STREAM, 18);
    assert_eq!(CMD_VENC_START_PUSH, 19);
    assert_eq!(CMD_VENC_STOP_PUSH, 20);
    assert_eq!(CMD_VI_SET_FLIP_MIRROR, 21);
    // OSD
    assert_eq!(CMD_OSD_INIT, 22);
    assert_eq!(CMD_OSD_SET_RECT, 23);
    assert_eq!(CMD_OSD_DRAW_STR, 24);
    assert_eq!(CMD_OSD_SET_ENABLE, 25);
    assert_eq!(CMD_OSD_SET_STYLE, 26);
    // Audio input / encoder / playback
    assert_eq!(CMD_AI_OPEN, 50);
    assert_eq!(CMD_AI_CLOSE, 51);
    assert_eq!(CMD_AI_SET_ADC_VOLUME, 52);
    assert_eq!(CMD_AI_SET_ASLC_VOLUME, 53);
    assert_eq!(CMD_AENC_OPEN, 54);
    assert_eq!(CMD_AENC_CLOSE, 55);
    assert_eq!(CMD_AENC_SET_ATTR, 56);
    assert_eq!(CMD_AUDIO_START_PUSH, 57);
    assert_eq!(CMD_AUDIO_STOP_PUSH, 58);
    assert_eq!(CMD_AUDIO_PLAY, 59);
    // Imaging / ISP
    assert_eq!(CMD_ISP_SET_BRIGHTNESS, 100);
    assert_eq!(CMD_ISP_SET_CONTRAST, 101);
    assert_eq!(CMD_ISP_SET_SATURATION, 102);
    assert_eq!(CMD_ISP_SET_SHARPNESS, 103);
    assert_eq!(CMD_ISP_SET_IR_FILTER, 104);
    assert_eq!(CMD_ISP_SET_WDR, 105);
    assert_eq!(CMD_ISP_GET_AE_LUMA, 106);
    assert_eq!(CMD_ISP_GET_LUM_FACTOR, 107);
    assert_eq!(CMD_ISP_GET_AE_ATTR, 108);
    assert_eq!(CMD_ISP_GET_AWB_STAT, 110);
    assert_eq!(CMD_ISP_SET_BLC, 111);
    assert_eq!(CMD_ISP_SET_WB_TYPE, 112);
    assert_eq!(CMD_ISP_SET_MWB_ATTR, 113);
    assert_eq!(CMD_ISP_GET_MWB_ATTR, 114);
    assert_eq!(CMD_ISP_SET_HUE, 115);
    assert_eq!(CMD_ISP_SET_POWER_HZ, 116);
    assert_eq!(CMD_ISP_SET_STYLE_ID, 117);
    assert_eq!(CMD_ISP_GET_BLC, 118);
    assert_eq!(CMD_ISP_AE_GET_RUN_INFO, 120);
    // Utility
    assert_eq!(CMD_GET_ERROR_NO, 200);
    assert_eq!(CMD_GET_ERROR_STR, 201);
    // Session
    assert_eq!(CMD_SHUTDOWN, 255);
    assert_eq!(CMD_HELLO, 300);
}

#[test]
fn test_status_constants_pinned() {
    assert_eq!(STATUS_OK, 0);
    assert_eq!(STATUS_ERROR, -1);
    assert_eq!(VD_STATUS_STALE_EPOCH, -2);
    assert_eq!(VD_STATUS_BUSY, -3);
}

#[test]
fn test_socket_paths_and_limits_pinned() {
    assert_eq!(CTRL_SOCKET_PATH, "/tmp/vd-ctrl.sock");
    assert_eq!(FRAME_MAIN_SOCKET_PATH, "/tmp/vd-frame-main.sock");
    assert_eq!(FRAME_SUB_SOCKET_PATH, "/tmp/vd-frame-sub.sock");
    assert_eq!(MAX_REQUEST_SIZE, 1_048_576);
    assert_eq!(MAX_CLIENTS, 4);
}

#[test]
fn test_lifecycle_commands_match_c_is_lifecycle_cmd() {
    // Exact set from the C dispatcher's is_lifecycle_cmd().
    const LIFECYCLE: &[i32] = &[
        CMD_VI_MATCH_SENSOR,
        CMD_VI_OPEN,
        CMD_VI_CLOSE,
        CMD_VI_SET_CHANNEL_ATTR,
        CMD_VI_SET_FLIP_MIRROR,
        CMD_VI_CAPTURE_ON,
        CMD_VI_CAPTURE_OFF,
        CMD_VPSS_INIT,
        CMD_VPSS_DESTROY,
        CMD_OSD_INIT,
        CMD_OSD_SET_RECT,
        CMD_OSD_DRAW_STR,
        CMD_OSD_SET_ENABLE,
        CMD_OSD_SET_STYLE,
        CMD_VENC_SET_CFG_PATH,
        CMD_VENC_OPEN,
        CMD_VENC_CLOSE,
        CMD_VENC_REQUEST_STREAM,
        CMD_VENC_CANCEL_STREAM,
        CMD_AI_OPEN,
        CMD_AI_CLOSE,
        CMD_AENC_OPEN,
        CMD_AENC_CLOSE,
        CMD_AENC_SET_ATTR,
        CMD_AUDIO_START_PUSH,
        CMD_AUDIO_STOP_PUSH,
        CMD_AUDIO_PLAY,
        CMD_SHUTDOWN,
    ];
    for &cmd in LIFECYCLE {
        assert!(is_lifecycle_command(cmd), "{cmd} must be lifecycle");
        assert!(is_known_command(cmd), "{cmd} must be known");
    }
    // Everything else defined in protocol.h is known but NOT lifecycle.
    const NON_LIFECYCLE: &[i32] = &[
        CMD_VI_GET_SENSOR_RESOLUTION,
        CMD_VENC_SET_RC,
        CMD_VENC_SET_IFRAME,
        CMD_VENC_GET_STREAM,
        CMD_VENC_RELEASE_STREAM,
        CMD_VENC_START_PUSH,
        CMD_VENC_STOP_PUSH,
        CMD_AI_SET_ADC_VOLUME,
        CMD_AI_SET_ASLC_VOLUME,
        CMD_ISP_SET_BRIGHTNESS,
        CMD_ISP_SET_CONTRAST,
        CMD_ISP_SET_SATURATION,
        CMD_ISP_SET_SHARPNESS,
        CMD_ISP_SET_IR_FILTER,
        CMD_ISP_SET_WDR,
        CMD_ISP_GET_AE_LUMA,
        CMD_ISP_GET_LUM_FACTOR,
        CMD_ISP_GET_AE_ATTR,
        CMD_ISP_GET_AWB_STAT,
        CMD_ISP_SET_BLC,
        CMD_ISP_SET_WB_TYPE,
        CMD_ISP_SET_MWB_ATTR,
        CMD_ISP_GET_MWB_ATTR,
        CMD_ISP_SET_HUE,
        CMD_ISP_SET_POWER_HZ,
        CMD_ISP_SET_STYLE_ID,
        CMD_ISP_GET_BLC,
        CMD_ISP_AE_GET_RUN_INFO,
        CMD_GET_ERROR_NO,
        CMD_GET_ERROR_STR,
        CMD_HELLO,
    ];
    for &cmd in NON_LIFECYCLE {
        assert!(!is_lifecycle_command(cmd), "{cmd} must not be lifecycle");
        assert!(is_known_command(cmd), "{cmd} must be known");
    }
}

#[test]
fn test_unknown_commands_are_neither_known_nor_lifecycle() {
    // Gaps kept in the C enum as comments only (109 unused, 119 unused).
    assert!(!is_known_command(0));
    assert!(!is_lifecycle_command(0));
    assert!(!is_known_command(109));
    assert!(!is_known_command(119));
    assert!(!is_known_command(99));
    assert!(!is_known_command(254));
    assert!(!is_known_command(256));
    assert!(!is_known_command(299));
    assert!(!is_known_command(301));
    assert!(!is_known_command(-1));
    assert!(!is_lifecycle_command(200));
    assert!(!is_lifecycle_command(300));
}

#[test]
fn test_request_header_exact_bytes_and_round_trip() {
    let hdr = encode_request_header(CMD_HELLO, 0x1234_5678);
    assert_eq!(hdr, [0x2c, 0x01, 0x00, 0x00, 0x78, 0x56, 0x34, 0x12]);
    assert_eq!(decode_request_header(&hdr), (CMD_HELLO, 0x1234_5678));

    // Negative command ids round-trip through i32 little-endian.
    let hdr = encode_request_header(-1, 0);
    assert_eq!(hdr, [0xff, 0xff, 0xff, 0xff, 0x00, 0x00, 0x00, 0x00]);
    assert_eq!(decode_request_header(&hdr), (-1, 0));

    let hdr = encode_request_header(CMD_SHUTDOWN, MAX_REQUEST_SIZE);
    assert_eq!(
        decode_request_header(&hdr),
        (CMD_SHUTDOWN, MAX_REQUEST_SIZE)
    );
}

#[test]
fn test_response_encoding_exact_bytes() {
    // [i32 status][u32 len][payload], little-endian.
    let resp = encode_response(STATUS_ERROR, &[1, 2, 3]);
    assert_eq!(
        resp,
        vec![
            0xff, 0xff, 0xff, 0xff, 0x03, 0x00, 0x00, 0x00, 0x01, 0x02, 0x03
        ]
    );
    let resp = encode_response(STATUS_OK, &[]);
    assert_eq!(resp, vec![0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00]);
    let hdr: [u8; 8] = resp[..8].try_into().unwrap();
    assert_eq!(decode_response_header(&hdr), (STATUS_OK, 0));

    let payload: Vec<u8> = (0u8..=255).collect();
    let resp = encode_response(VD_STATUS_STALE_EPOCH, &payload);
    assert_eq!(resp.len(), 8 + payload.len());
    let hdr: [u8; 8] = resp[..8].try_into().unwrap();
    assert_eq!(decode_response_header(&hdr), (VD_STATUS_STALE_EPOCH, 256));
    assert_eq!(&resp[8..], &payload[..]);
}

#[test]
fn test_frame_notification_exact_bytes_and_round_trip() {
    // The 20-byte layout pinned by the C test_read_push_notification case:
    // slot_index=2, frame_len=0x1234, flags=LAST_FRAGMENT, stream=sub, seq=102.
    let raw: [u8; 20] = [
        0x02, 0x00, 0x00, 0x00, // slot_index = 2
        0x34, 0x12, 0x00, 0x00, // frame_len = 0x1234
        0x01, 0x00, 0x00, 0x00, // flags = VD_NOTIFY_LAST_FRAGMENT
        0x01, 0x00, 0x00, 0x00, // stream_id = sub
        0x66, 0x00, 0x00, 0x00, // seq_no = 102
    ];
    let notif = FrameNotification::from_le_bytes(&raw);
    assert_eq!(notif.slot_index, 2);
    assert_eq!(notif.frame_len, 0x1234);
    assert_eq!(notif.flags, VD_NOTIFY_LAST_FRAGMENT);
    assert_eq!(notif.stream_id, STREAM_SUB);
    assert_eq!(notif.seq_no, 102);
    assert_eq!(notif.to_le_bytes(), raw);

    // Drop notification shape from the C client test: flags bit 2, all else zero.
    let drop = FrameNotification {
        slot_index: 0,
        frame_len: 0,
        flags: VD_NOTIFY_FRAME_DROPPED,
        stream_id: STREAM_MAIN,
        seq_no: 9,
    };
    let bytes = drop.to_le_bytes();
    assert_eq!(bytes.len(), 20);
    assert_eq!(bytes[8], 0x04);
    assert_eq!(FrameNotification::from_le_bytes(&bytes), drop);
}

#[test]
fn test_notify_flags_and_stream_ids_pinned() {
    assert_eq!(VD_NOTIFY_LAST_FRAGMENT, 1 << 0);
    assert_eq!(VD_NOTIFY_SOCKET_FALLBACK, 1 << 1);
    assert_eq!(VD_NOTIFY_FRAME_DROPPED, 1 << 2);
    assert_eq!(STREAM_MAIN, 0);
    assert_eq!(STREAM_SUB, 1);
    assert_eq!(STREAM_AUDIO, 2);
}
