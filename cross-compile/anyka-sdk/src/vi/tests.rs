use super::*;
use crate::isp::Isp3dNrRef;

fn attr_for(sensor: Resolution, main: Resolution, sub: Resolution) -> ChannelAttr {
    ChannelAttr {
        crop: Rect {
            left: 0,
            top: 0,
            width: sensor.width,
            height: sensor.height,
        },
        main,
        sub,
    }
}

fn res(width: u32, height: u32) -> Resolution {
    Resolution { width, height }
}

#[test]
fn test_channel_attr_accepts_live_geometry() {
    let sensor = res(1280, 720);
    let attr = ChannelAttr {
        crop: Rect {
            left: 0,
            top: 0,
            width: 1280,
            height: 720,
        },
        main: res(1280, 720),
        sub: res(640, 360),
    };
    assert_eq!(attr.normalize(sensor).expect("live geometry"), attr);
}

#[test]
fn test_channel_attr_aligns_width_to_32_and_height_to_8() {
    let sensor = res(1280, 720);
    let attr = ChannelAttr {
        crop: Rect {
            left: 0,
            top: 0,
            width: 100,
            height: 50,
        },
        main: res(640, 480),
        sub: res(18, 18),
    };
    let normalized = attr.normalize(sensor).expect("aligned geometry");
    assert_eq!(normalized.main, res(640, 480));
    assert_eq!(normalized.sub, res(32, 24));
    assert_eq!(
        normalized.crop,
        Rect {
            left: 0,
            top: 0,
            width: 128,
            height: 56,
        }
    );
}

#[test]
fn test_channel_attr_rejects_main_range() {
    let cases = [
        (res(1280, 720), res(608, 480)),
        (res(1920, 1080), res(1281, 720)),
        (res(1280, 1080), res(1280, 961)),
        (res(1024, 720), res(1280, 720)),
    ];
    for (sensor, main) in cases {
        let attr = attr_for(sensor, main, res(640, 360));
        assert!(
            matches!(attr.normalize(sensor), Err(ViError::InvalidGeometry(_))),
            "main {main:?} should be rejected for sensor {sensor:?}"
        );
    }
}

#[test]
fn test_channel_attr_rejects_sub_range() {
    let cases = [
        (res(1280, 720), res(640, 480), res(1, 1)),
        (res(1280, 720), res(1280, 720), res(672, 480)),
        (res(1280, 720), res(1280, 720), res(640, 488)),
        (res(1280, 720), res(640, 480), res(672, 360)),
    ];
    for (sensor, main, sub) in cases {
        let attr = attr_for(sensor, main, sub);
        assert!(
            matches!(attr.normalize(sensor), Err(ViError::InvalidGeometry(_))),
            "sub {sub:?} should be rejected for main {main:?}"
        );
    }
}

#[test]
fn test_channel_attr_rejects_bad_crop() {
    let sensor = res(1280, 720);
    let cases = [
        Rect { left: -1, top: 0, width: 100, height: 50 },
        Rect { left: 0, top: -1, width: 100, height: 50 },
        Rect { left: 0, top: 0, width: 0, height: 50 },
        Rect { left: 0, top: 0, width: 100, height: 0 },
        Rect { left: 100, top: 0, width: 1200, height: 50 },
        Rect { left: 0, top: 100, width: 100, height: 700 },
    ];
    for crop in cases {
        let attr = ChannelAttr {
            crop,
            main: res(640, 480),
            sub: res(640, 360),
        };
        assert!(
            matches!(attr.normalize(sensor), Err(ViError::InvalidGeometry(_))),
            "crop {crop:?} should be rejected"
        );
    }
}

#[test]
fn test_channel_attr_rejects_alignment_overflow() {
    let sensor = res(1280, 720);
    let main_overflow = attr_for(sensor, res(u32::MAX, 480), res(640, 360));
    assert!(matches!(
        main_overflow.normalize(sensor),
        Err(ViError::InvalidGeometry(_))
    ));
    let crop_overflow = ChannelAttr {
        crop: Rect {
            left: 0,
            top: 0,
            width: u32::MAX,
            height: 50,
        },
        main: res(640, 480),
        sub: res(640, 360),
    };
    assert!(matches!(
        crop_overflow.normalize(sensor),
        Err(ViError::InvalidGeometry(_))
    ));
}

#[test]
fn test_buffer_layout_live_geometry() {
    let layout = buffer_layout(res(1280, 720), res(640, 360), res(1280, 720))
        .expect("live layout");
    assert_eq!(layout.main_len, 1_382_400);
    assert_eq!(layout.sub_len, 345_600);
    assert_eq!(layout.slot_len, 2_306_048);
}

#[test]
fn test_buffer_layout_sub_floor() {
    let layout = buffer_layout(res(1280, 720), res(320, 240), res(1280, 720))
        .expect("sub floor layout");
    assert_eq!(layout.sub_len, 115_200);
    assert_eq!(layout.slot_len, 2_306_048);
}

#[test]
fn test_buffer_layout_640x480_sub() {
    let layout = buffer_layout(res(1280, 720), res(640, 480), res(1280, 720))
        .expect("640x480 sub layout");
    assert_eq!(layout.sub_len, 460_800);
    assert_eq!(layout.slot_len, 2_306_048);
}

#[test]
fn test_buffer_layout_small_sensor() {
    let layout = buffer_layout(res(640, 480), res(320, 240), res(640, 480))
        .expect("small sensor layout");
    assert_eq!(layout.main_len, 460_800);
    assert_eq!(layout.sub_len, 115_200);
    assert_eq!(layout.slot_len, 1_384_448);
}

#[test]
fn test_buffer_layout_rejects_overflow() {
    let result = buffer_layout(
        res(u32::MAX, u32::MAX),
        res(640, 360),
        res(1280, 720),
    );
    assert!(matches!(result, Err(ViError::InvalidGeometry(_))));
}

#[test]
fn test_three_d_nr_layout_and_ref_addresses() {
    let layout = three_d_nr_layout();
    assert_eq!(layout.bytes, 2_764_800);
    assert_eq!(layout.y_len, 1_843_200);
    assert_eq!(layout.u_offset, 1_843_200);
    assert_eq!(layout.u_len, 460_800);
    assert_eq!(layout.v_offset, 2_304_000);
    assert_eq!(layout.v_len, 460_800);
    let reference = three_d_nr_ref(0x8000_0000, &layout).expect("3D-NR reference");
    assert_eq!(
        reference,
        Isp3dNrRef {
            y_addr: 0x8000_0000,
            y_size: 1_843_200,
            u_addr: 0x801c_2000,
            u_size: 460_800,
            v_addr: 0x8023_2800,
            v_size: 460_800,
        }
    );
}

#[test]
fn test_three_d_nr_ref_rejects_address_overflow() {
    let layout = three_d_nr_layout();
    assert!(matches!(
        three_d_nr_ref(u32::MAX, &layout),
        Err(ViError::InvalidGeometry(_))
    ));
}
