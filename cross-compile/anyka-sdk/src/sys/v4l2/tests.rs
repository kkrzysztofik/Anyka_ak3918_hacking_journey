use super::*;
use std::io;
use std::mem::{offset_of, size_of};
use std::path::Path;

#[test]
fn test_v4l2_struct_sizes_and_offsets_match_arm_headers() {
    assert_eq!(size_of::<V4l2Buffer>(), 68);
    assert_eq!(offset_of!(V4l2Buffer, kind), 4);
    assert_eq!(offset_of!(V4l2Buffer, timestamp_sec), 20);
    assert_eq!(offset_of!(V4l2Buffer, sequence), 44);
    assert_eq!(offset_of!(V4l2Buffer, memory), 48);
    assert_eq!(offset_of!(V4l2Buffer, userptr), 52);
    assert_eq!(offset_of!(V4l2Buffer, length), 56);
    assert_eq!(size_of::<V4l2RequestBuffers>(), 20);
    assert_eq!(size_of::<V4l2Format>(), 204);
    assert_eq!(offset_of!(V4l2Format, pix.width), 4);
    assert_eq!(offset_of!(V4l2Format, pix.pixelformat), 12);
    assert_eq!(size_of::<V4l2Streamparm>(), 204);
    assert_eq!(offset_of!(V4l2Streamparm, raw), 4);
    assert_eq!(size_of::<V4l2Cropcap>(), 44);
    assert_eq!(offset_of!(V4l2Cropcap, bounds.width), 12);
    assert_eq!(size_of::<V4l2Crop>(), 20);
    assert_eq!(size_of::<V4l2Capability>(), 104);
    assert_eq!(offset_of!(V4l2Capability, capabilities), 84);
}

// These constants were independently recomputed from `_IOC(...)` and checked
// against the ARM headers; this test pins them against accidental edits.
#[test]
fn test_v4l2_ioctl_numbers_are_pinned() {
    assert_eq!(V4L2_BUF_TYPE_VIDEO_CAPTURE, 0x1);
    assert_eq!(V4L2_MEMORY_USERPTR, 0x2);
    assert_eq!(V4L2_FIELD_INTERLACED, 0x4);
    assert_eq!(V4L2_PIX_FMT_YUYV, 0x5659_5559);
    assert_eq!(V4L2_CAP_VIDEO_CAPTURE, 0x1);
    assert_eq!(VIDIOC_QUERYCAP, 0x8068_5600);
    assert_eq!(VIDIOC_CROPCAP, 0xc02c_563a);
    assert_eq!(VIDIOC_S_CROP, 0x4014_563c);
    assert_eq!(VIDIOC_S_FMT, 0xc0cc_5605);
    assert_eq!(VIDIOC_S_PARM, 0xc0cc_5616);
    assert_eq!(VIDIOC_REQBUFS, 0xc014_5608);
    assert_eq!(VIDIOC_QBUF, 0xc044_560f);
    assert_eq!(VIDIOC_DQBUF, 0xc044_5611);
    assert_eq!(VIDIOC_STREAMON, 0x4004_5612);
    assert_eq!(VIDIOC_STREAMOFF, 0x4004_5613);
}

#[test]
fn test_v4l2_ch2_streamparm_encodes_private_payload() {
    let parm = V4l2Streamparm::ch2_output(640, 360);
    assert_eq!(parm.kind, 1);
    let word =
        |offset: usize| u32::from_ne_bytes(parm.raw[offset..offset + 4].try_into().expect("word"));
    assert_eq!(word(0), 1);
    assert_eq!(word(4), 640);
    assert_eq!(word(8), 360);
}

#[test]
fn test_v4l2_open_reports_path() {
    match V4l2Device::open_path(Path::new("/does/not/exist")) {
        Err(V4l2Error::Open { path, .. }) => assert_eq!(path, Path::new("/does/not/exist")),
        Err(other) => panic!("unexpected error: {other:?}"),
        Ok(_) => panic!("open unexpectedly succeeded"),
    }
}

#[test]
fn test_v4l2_ioctl_retry_predicate_only_accepts_eintr() {
    assert!(should_retry_ioctl(&io::Error::from_raw_os_error(
        libc::EINTR
    )));
    assert!(!should_retry_ioctl(&io::Error::from_raw_os_error(
        libc::EINVAL
    )));
}

#[test]
fn test_poll_ready_surfaces_poll_errors() {
    assert!(poll_ready(libc::POLLIN).expect("readable"));
    for revents in [libc::POLLERR, libc::POLLHUP, libc::POLLNVAL] {
        assert!(poll_ready(revents).is_err(), "revents {revents:#x}");
    }
}
