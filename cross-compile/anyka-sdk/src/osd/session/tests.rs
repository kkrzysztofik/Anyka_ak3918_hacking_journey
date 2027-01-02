use super::{Osd, channel_canvas_max, validate_rect};
use crate::osd::{OsdChannel, OsdError};
use crate::vi::Resolution;

#[test]
fn test_channel_dims_caps_main_and_sub_width() {
    let main_video = Resolution {
        width: 1280,
        height: 720,
    };
    assert_eq!(
        channel_canvas_max(main_video, OsdChannel::Main),
        Resolution {
            width: 1024,
            height: 720,
        }
    );
    let sub_video = Resolution {
        width: 640,
        height: 360,
    };
    assert_eq!(channel_canvas_max(sub_video, OsdChannel::Sub), sub_video);
    assert_eq!(
        channel_canvas_max(main_video, OsdChannel::Sub),
        Resolution {
            width: 640,
            height: 720,
        }
    );
}

#[test]
fn test_validate_rect_checks_bounds_size_and_alignment() {
    let video = Resolution {
        width: 1280,
        height: 720,
    };
    let max_canvas = Resolution {
        width: 1024,
        height: 720,
    };
    // A full-frame main canvas passes.
    assert!(validate_rect(video, max_canvas, 32, 0, 0, 1024, 720).is_ok());
    // Odd width fails alignment.
    assert!(matches!(
        validate_rect(video, max_canvas, 32, 0, 0, 1023, 720),
        Err(OsdError::InvalidRect)
    ));
    // Zero dimensions fail.
    assert!(matches!(
        validate_rect(video, max_canvas, 32, 0, 0, 0, 720),
        Err(OsdError::InvalidRect)
    ));
    // Width below the channel glyph height fails.
    assert!(matches!(
        validate_rect(video, max_canvas, 32, 0, 0, 16, 720),
        Err(OsdError::InvalidRect)
    ));
    // Negative origins fail.
    assert!(matches!(
        validate_rect(video, max_canvas, 32, -1, 0, 1024, 720),
        Err(OsdError::InvalidRect)
    ));
    assert!(matches!(
        validate_rect(video, max_canvas, 32, 0, -1, 1024, 720),
        Err(OsdError::InvalidRect)
    ));
    // x + width past the video width fails.
    assert!(matches!(
        validate_rect(video, max_canvas, 32, 300, 0, 1024, 720),
        Err(OsdError::InvalidRect)
    ));
    // A canvas wider than the sub-channel cap fails even inside the video.
    let sub_max = Resolution {
        width: 640,
        height: 720,
    };
    assert!(matches!(
        validate_rect(video, sub_max, 16, 0, 0, 700, 720),
        Err(OsdError::InvalidRect)
    ));
}

#[test]
fn test_osd_is_send() {
    fn assert_send<T: Send>() {}
    assert_send::<Osd>();
}

#[test]
fn test_osd_owner_is_exclusive() {
    let owner = super::OsdOwner::claim().expect("first OSD owner");
    assert!(matches!(
        super::OsdOwner::claim(),
        Err(OsdError::AlreadyOpen)
    ));
    drop(owner);
    assert!(super::OsdOwner::claim().is_ok());
}
