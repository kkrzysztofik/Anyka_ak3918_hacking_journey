//! VI handler tests: the checked channel-attr conversion (pure). The
//! hardware-free Backend paths live in `crate::backend`'s tests.

use super::*;

#[test]
fn test_channel_attr_from_rejects_negative_dimensions() {
    let base = [0, 0, 1280, 720, 1280, 720, 0, 0, 640, 360, 0, 0];
    // Negative crop width/height.
    let mut values = base;
    values[2] = -1;
    assert_eq!(channel_attr_from(values), None);
    let mut values = base;
    values[3] = -1;
    assert_eq!(channel_attr_from(values), None);
    // Negative main width/height.
    let mut values = base;
    values[4] = -1;
    assert_eq!(channel_attr_from(values), None);
    let mut values = base;
    values[5] = -1;
    assert_eq!(channel_attr_from(values), None);
    // Negative sub width/height.
    let mut values = base;
    values[8] = -1;
    assert_eq!(channel_attr_from(values), None);
    let mut values = base;
    values[9] = -1;
    assert_eq!(channel_attr_from(values), None);
}

#[test]
fn test_channel_attr_from_converts_and_ignores_max_fields() {
    // crop l/t/w/h, main w/h/max, sub w/h/max; the max fields are ignored.
    let values = [0, 0, 1280, 720, 1280, 720, 999, 888, 640, 360, 777, 666];
    let attr = channel_attr_from(values).expect("valid attr");
    assert_eq!(
        attr,
        ChannelAttr {
            crop: Rect {
                left: 0,
                top: 0,
                width: 1280,
                height: 720,
            },
            main: Resolution {
                width: 1280,
                height: 720,
            },
            sub: Resolution {
                width: 640,
                height: 360,
            },
        }
    );
}

#[test]
fn test_channel_attr_from_keeps_signed_crop_origin() {
    // Crop left/top stay signed (C passes them through as `int`).
    let values = [-16, -8, 1280, 720, 1280, 720, 0, 0, 640, 360, 0, 0];
    let attr = channel_attr_from(values).expect("valid attr");
    assert_eq!(attr.crop.left, -16);
    assert_eq!(attr.crop.top, -8);
}
