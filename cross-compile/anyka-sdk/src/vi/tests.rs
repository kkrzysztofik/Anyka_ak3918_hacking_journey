use super::*;
use crate::isp::{
    Isp3dNrRef, IspDiagnostic, IspEffect, IspError, IspFlipMirror, IspPort, fixture_cfg,
};
use crate::sys::ion::IonError;
use crate::sys::isp::{
    AK_ISP_GET_FRAME_RATE, AK_ISP_VP_GET_BLC, AK_ISP_VP_SET_BLC, IspFrameRateAttr, attr_to_bytes,
};
use crate::sys::v4l2::V4l2Buffer;
use std::collections::{HashMap, VecDeque};
use std::io;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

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
        Rect {
            left: -1,
            top: 0,
            width: 100,
            height: 50,
        },
        Rect {
            left: 0,
            top: -1,
            width: 100,
            height: 50,
        },
        Rect {
            left: 0,
            top: 0,
            width: 0,
            height: 50,
        },
        Rect {
            left: 0,
            top: 0,
            width: 100,
            height: 0,
        },
        Rect {
            left: 100,
            top: 0,
            width: 1200,
            height: 50,
        },
        Rect {
            left: 0,
            top: 100,
            width: 100,
            height: 700,
        },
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
    let layout = buffer_layout(res(1280, 720), res(640, 360), res(1280, 720)).expect("live layout");
    assert_eq!(layout.main_len, 1_382_400);
    assert_eq!(layout.sub_len, 345_600);
    assert_eq!(layout.slot_len, 2_306_048);
}

#[test]
fn test_buffer_layout_sub_floor() {
    let layout =
        buffer_layout(res(1280, 720), res(320, 240), res(1280, 720)).expect("sub floor layout");
    assert_eq!(layout.sub_len, 115_200);
    assert_eq!(layout.slot_len, 2_306_048);
}

#[test]
fn test_buffer_layout_640x480_sub() {
    let layout =
        buffer_layout(res(1280, 720), res(640, 480), res(1280, 720)).expect("640x480 sub layout");
    assert_eq!(layout.sub_len, 460_800);
    assert_eq!(layout.slot_len, 2_306_048);
}

#[test]
fn test_buffer_layout_small_sensor() {
    let layout =
        buffer_layout(res(640, 480), res(320, 240), res(640, 480)).expect("small sensor layout");
    assert_eq!(layout.main_len, 460_800);
    assert_eq!(layout.sub_len, 115_200);
    assert_eq!(layout.slot_len, 1_384_448);
}

#[test]
fn test_buffer_layout_rejects_overflow() {
    let result = buffer_layout(res(u32::MAX, u32::MAX), res(640, 360), res(1280, 720));
    assert!(matches!(result, Err(ViError::InvalidGeometry(_))));
}

#[test]
fn test_three_d_nr_layout_and_ref_addresses() {
    let layout = three_d_nr_layout();
    assert_eq!(layout.bytes, 3_686_400);
    assert_eq!(layout.y_len, 2_457_600);
    assert_eq!(layout.u_offset, 2_457_600);
    assert_eq!(layout.u_len, 614_400);
    assert_eq!(layout.v_offset, 3_072_000);
    assert_eq!(layout.v_len, 614_400);
    let reference = three_d_nr_ref(0x8000_0000, &layout).expect("3D-NR reference");
    assert_eq!(
        reference,
        Isp3dNrRef {
            y_addr: 0x8000_0000,
            y_size: 2_457_600,
            u_addr: 0x8025_8000,
            u_size: 614_400,
            v_addr: 0x802e_e000,
            v_size: 614_400,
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

#[test]
fn test_vi_owner_claim_is_exclusive_until_released() {
    let first = claim_vi_owner().expect("first owner");
    assert!(matches!(claim_vi_owner(), Err(ViError::AlreadyOpen)));
    drop(first);
    let second = claim_vi_owner().expect("owner released on drop");
    drop(second);
}

#[derive(Default)]
struct VideoState {
    bounds: (u32, u32),
    crop_calls: Vec<(i32, i32, u32, u32)>,
    main_formats: Vec<(u32, u32)>,
    sub_formats: Vec<(u32, u32)>,
    request_counts: Vec<u32>,
    queue_calls: Vec<(u32, u32, u32)>,
    stream_on: usize,
    stream_off: usize,
    queued: VecDeque<(u32, u32, u32)>,
    dequeue_errors: VecDeque<i32>,
    timestamp_overrides: VecDeque<(i32, i32)>,
    next_timestamp_ms: i64,
    poll_ready: bool,
    poll_error: Option<i32>,
    fail_queue: Option<i32>,
    fail_stream_off: Option<i32>,
    fail_crop: bool,
    corrupt_userptr_once: bool,
    dequeue_count: usize,
}

impl VideoState {
    fn new() -> Self {
        Self {
            bounds: (1280, 720),
            crop_calls: Vec::new(),
            main_formats: Vec::new(),
            sub_formats: Vec::new(),
            request_counts: Vec::new(),
            queue_calls: Vec::new(),
            stream_on: 0,
            stream_off: 0,
            queued: VecDeque::new(),
            dequeue_errors: VecDeque::new(),
            timestamp_overrides: VecDeque::new(),
            next_timestamp_ms: 1000,
            poll_ready: true,
            poll_error: None,
            fail_queue: None,
            fail_stream_off: None,
            fail_crop: false,
            corrupt_userptr_once: false,
            dequeue_count: 0,
        }
    }

    fn clear_calls(&mut self) {
        self.crop_calls.clear();
        self.main_formats.clear();
        self.sub_formats.clear();
        self.request_counts.clear();
        self.queue_calls.clear();
        self.stream_on = 0;
        self.stream_off = 0;
        self.dequeue_count = 0;
    }
}

struct FakeVideo {
    state: Arc<Mutex<VideoState>>,
}

impl FakeVideo {
    fn new() -> (Self, Arc<Mutex<VideoState>>) {
        let state = Arc::new(Mutex::new(VideoState::new()));
        (
            Self {
                state: Arc::clone(&state),
            },
            state,
        )
    }
}

impl VideoPort for FakeVideo {
    fn querycap(&mut self) -> Result<u32, ViError> {
        Ok(1)
    }

    fn cropcap_bounds(&mut self) -> Result<(u32, u32), ViError> {
        Ok(self.state.lock().expect("video").bounds)
    }

    fn set_crop(&mut self, left: i32, top: i32, width: u32, height: u32) -> Result<(), ViError> {
        let mut state = self.state.lock().expect("video");
        if state.fail_crop {
            return Err(ViError::V4l2 {
                operation: "VIDIOC_S_CROP",
                source: io::Error::from_raw_os_error(libc::EIO),
            });
        }
        state.crop_calls.push((left, top, width, height));
        Ok(())
    }

    fn set_main_format(&mut self, width: u32, height: u32) -> Result<(), ViError> {
        self.state
            .lock()
            .expect("video")
            .main_formats
            .push((width, height));
        Ok(())
    }

    fn set_sub_format(&mut self, width: u32, height: u32) -> Result<(), ViError> {
        self.state
            .lock()
            .expect("video")
            .sub_formats
            .push((width, height));
        Ok(())
    }

    fn request_buffers(&mut self, count: u32) -> Result<(), ViError> {
        let mut state = self.state.lock().expect("video");
        state.request_counts.push(count);
        state.queued.clear();
        Ok(())
    }

    fn queue_buffer(&mut self, index: u32, userptr: u32, length: u32) -> Result<(), ViError> {
        let mut state = self.state.lock().expect("video");
        if let Some(errno) = state.fail_queue {
            return Err(ViError::V4l2 {
                operation: "VIDIOC_QBUF",
                source: io::Error::from_raw_os_error(errno),
            });
        }
        state.queue_calls.push((index, userptr, length));
        state.queued.push_back((index, userptr, length));
        Ok(())
    }

    fn dequeue_buffer(&mut self) -> Result<V4l2Buffer, ViError> {
        let mut state = self.state.lock().expect("video");
        if let Some(errno) = state.dequeue_errors.pop_front() {
            return Err(ViError::V4l2 {
                operation: "VIDIOC_DQBUF",
                source: io::Error::from_raw_os_error(errno),
            });
        }
        let Some((index, userptr, length)) = state.queued.pop_front() else {
            return Err(ViError::V4l2 {
                operation: "VIDIOC_DQBUF",
                source: io::Error::from_raw_os_error(libc::EAGAIN),
            });
        };
        let userptr = if state.corrupt_userptr_once {
            state.corrupt_userptr_once = false;
            userptr.wrapping_add(4)
        } else {
            userptr
        };
        let (timestamp_sec, timestamp_usec) =
            if let Some(override_ts) = state.timestamp_overrides.pop_front() {
                override_ts
            } else {
                let millis = state.next_timestamp_ms;
                state.next_timestamp_ms += 33;
                ((millis / 1000) as i32, ((millis % 1000) * 1000) as i32)
            };
        state.dequeue_count += 1;
        let sequence = state.dequeue_count as u32;
        Ok(V4l2Buffer {
            index,
            kind: 1,
            bytesused: length,
            flags: 0,
            field: 4,
            timestamp_sec,
            timestamp_usec,
            timecode: [0; 16],
            sequence,
            memory: 2,
            userptr,
            length,
            input: 0,
            reserved: 0,
        })
    }

    fn poll_readable(&mut self, _timeout: Duration) -> Result<bool, ViError> {
        let state = self.state.lock().expect("video");
        if let Some(errno) = state.poll_error {
            return Err(ViError::V4l2 {
                operation: "poll",
                source: io::Error::from_raw_os_error(errno),
            });
        }
        if state.queued.is_empty() {
            return Err(ViError::V4l2 {
                operation: "poll",
                source: io::Error::from_raw_os_error(libc::EIO),
            });
        }
        Ok(state.poll_ready)
    }

    fn stream_on(&mut self) -> Result<(), ViError> {
        self.state.lock().expect("video").stream_on += 1;
        Ok(())
    }

    fn stream_off(&mut self) -> Result<(), ViError> {
        let mut state = self.state.lock().expect("video");
        state.stream_off += 1;
        if let Some(errno) = state.fail_stream_off {
            return Err(ViError::V4l2 {
                operation: "VIDIOC_STREAMOFF",
                source: io::Error::from_raw_os_error(errno),
            });
        }
        state.queued.clear();
        Ok(())
    }
}

struct FakeBuffer {
    phys: u32,
    userptr: u32,
    data: Vec<u8>,
}

impl DmaBuffer for FakeBuffer {
    fn phys(&self) -> u32 {
        self.phys
    }

    fn userptr(&self) -> Result<u32, ViError> {
        Ok(self.userptr)
    }

    fn byte_len(&self) -> usize {
        self.data.len()
    }

    fn bytes(&self) -> &[u8] {
        &self.data
    }
}

struct FakeAllocatorState {
    allocations: Vec<usize>,
    buffers: Vec<Arc<dyn DmaBuffer>>,
    next_phys: u32,
    next_userptr: u32,
    fail_after: Option<usize>,
}

impl FakeAllocatorState {
    fn clear(&mut self) {
        self.allocations.clear();
        self.buffers.clear();
        self.fail_after = None;
    }
}

struct FakeAllocator {
    state: Arc<Mutex<FakeAllocatorState>>,
}

impl FakeAllocator {
    fn new(base_phys: u32) -> (Self, Arc<Mutex<FakeAllocatorState>>) {
        let state = Arc::new(Mutex::new(FakeAllocatorState {
            allocations: Vec::new(),
            buffers: Vec::new(),
            next_phys: base_phys,
            next_userptr: 0x7000_0000,
            fail_after: None,
        }));
        (
            Self {
                state: Arc::clone(&state),
            },
            state,
        )
    }
}

impl BufferAllocator for FakeAllocator {
    fn alloc(&self, len: usize) -> Result<Arc<dyn DmaBuffer>, IonError> {
        let mut state = self.state.lock().expect("allocator");
        if let Some(limit) = state.fail_after
            && state.allocations.len() >= limit
        {
            return Err(IonError::OutOfMemory);
        }
        let phys = state.next_phys;
        let userptr = state.next_userptr;
        let len32 = u32::try_from(len).expect("fake allocation fits u32");
        state.next_phys = state.next_phys.wrapping_add(len32);
        state.next_userptr = state.next_userptr.wrapping_add(0x0030_0000);
        let data: Vec<u8> = (0..len).map(|index| (index % 251) as u8).collect();
        let buffer: Arc<dyn DmaBuffer> = Arc::new(FakeBuffer {
            phys,
            userptr,
            data,
        });
        state.allocations.push(len);
        state.buffers.push(Arc::clone(&buffer));
        Ok(buffer)
    }
}

struct FakeIspState {
    writes: Vec<(u32, Vec<u8>)>,
    reads: HashMap<u32, Vec<u8>>,
    sensor: Vec<Vec<u8>>,
    refs: Vec<Isp3dNrRef>,
    flip_mirror: Vec<IspFlipMirror>,
    fail_command: Option<(u32, i32)>,
}

struct FakeIsp {
    state: Arc<Mutex<FakeIspState>>,
}

impl FakeIsp {
    fn new() -> (Self, Arc<Mutex<FakeIspState>>) {
        let mut reads = HashMap::new();
        reads.insert(
            AK_ISP_GET_FRAME_RATE,
            attr_to_bytes(&IspFrameRateAttr {
                hight_light_frame_rate: 15,
                hight_light_max_exp_time: 1500,
                hight_light_to_low_light_gain: 24,
                low_light_frame_rate: 15,
                low_light_max_exp_time: 1500,
                low_light_to_hight_light_gain: 24,
            }),
        );
        let state = Arc::new(Mutex::new(FakeIspState {
            writes: Vec::new(),
            reads,
            sensor: Vec::new(),
            refs: Vec::new(),
            flip_mirror: Vec::new(),
            fail_command: None,
        }));
        (
            Self {
                state: Arc::clone(&state),
            },
            state,
        )
    }
}

impl IspPort for FakeIsp {
    fn write_module(&mut self, command: u32, payload: &[u8]) -> io::Result<()> {
        let mut state = self.state.lock().expect("isp");
        if let Some((fail_command, errno)) = state.fail_command
            && fail_command == command
        {
            return Err(io::Error::from_raw_os_error(errno));
        }
        state.writes.push((command, payload.to_vec()));
        Ok(())
    }

    fn load_sensor(&mut self, registers: &[u8]) -> io::Result<()> {
        self.state
            .lock()
            .expect("isp")
            .sensor
            .push(registers.to_vec());
        Ok(())
    }

    fn set_3d_nr_ref(&mut self, attr: &Isp3dNrRef) -> io::Result<()> {
        self.state.lock().expect("isp").refs.push(*attr);
        Ok(())
    }

    fn set_flip_mirror(&mut self, info: &IspFlipMirror) -> io::Result<()> {
        self.state.lock().expect("isp").flip_mirror.push(*info);
        Ok(())
    }

    fn isp_ioctl_read(&mut self, command: u32, out: &mut [u8]) -> io::Result<()> {
        let state = self.state.lock().expect("isp");
        match state.reads.get(&command) {
            Some(buffer) if buffer.len() == out.len() => {
                out.copy_from_slice(buffer);
                Ok(())
            }
            Some(_) => Err(io::Error::from_raw_os_error(libc::EINVAL)),
            None => Err(io::Error::from_raw_os_error(libc::ENOTTY)),
        }
    }

    fn isp_ioctl_write(&mut self, command: u32, data: &[u8]) -> io::Result<()> {
        let mut state = self.state.lock().expect("isp");
        if let Some((fail_command, errno)) = state.fail_command
            && fail_command == command
        {
            return Err(io::Error::from_raw_os_error(errno));
        }
        state.writes.push((command, data.to_vec()));
        Ok(())
    }
}

type SessionParts = (
    Vi,
    Arc<Mutex<VideoState>>,
    Arc<Mutex<FakeAllocatorState>>,
    Arc<Mutex<FakeIspState>>,
);

fn live_attr() -> ChannelAttr {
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
}

fn open_session() -> SessionParts {
    let cfg = fixture_cfg(4);
    let (video, video_state) = FakeVideo::new();
    let (isp, isp_state) = FakeIsp::new();
    let (allocator, allocator_state) = FakeAllocator::new(0x8800_0000);
    let vi = super::open_with_ports(&cfg, Box::new(video), Box::new(isp), Arc::new(allocator))
        .expect("open VI");
    (vi, video_state, allocator_state, isp_state)
}

fn configured_session() -> SessionParts {
    let (mut vi, video_state, allocator_state, isp_state) = open_session();
    vi.set_channel_attr(live_attr()).expect("configure VI");
    (vi, video_state, allocator_state, isp_state)
}

#[test]
fn test_validate_capabilities_requires_video_capture() {
    assert!(super::validate_capabilities(0x1).is_ok());
    assert!(matches!(
        super::validate_capabilities(0),
        Err(ViError::UnsupportedDevice { capabilities: 0 })
    ));
    assert!(matches!(
        super::validate_capabilities(0x0400_0000),
        Err(ViError::UnsupportedDevice {
            capabilities: 0x0400_0000
        })
    ));
}

#[test]
fn test_sensor_resolution_returns_cropcap_bounds_and_rejects_zero() {
    let (vi, video_state, _allocator_state, _isp_state) = open_session();
    assert_eq!(
        vi.sensor_resolution().expect("sensor bounds"),
        Resolution {
            width: 1280,
            height: 720
        }
    );
    video_state.lock().expect("video").bounds = (0, 0);
    assert!(matches!(
        vi.sensor_resolution(),
        Err(ViError::InvalidSensorResolution {
            width: 0,
            height: 0
        })
    ));
}

#[test]
fn test_channel_geometry_returns_configured_main_and_sub_resolutions() {
    let (mut vi, _video_state, _allocator_state, _isp_state) = open_session();
    assert!(matches!(vi.channel_geometry(), Err(ViError::NotConfigured)));
    vi.set_channel_attr(live_attr()).expect("configure VI");
    assert_eq!(
        vi.channel_geometry().expect("channel geometry"),
        (
            Resolution {
                width: 1280,
                height: 720,
            },
            Resolution {
                width: 640,
                height: 360,
            },
        )
    );
}

#[test]
fn test_set_channel_attr_configures_v4l2_and_3dnr_once() {
    let (mut vi, video_state, allocator_state, isp_state) = open_session();
    assert!(vi.isp_diagnostics().is_empty());
    vi.set_channel_attr(live_attr()).expect("configure VI");
    assert_eq!(
        allocator_state.lock().expect("allocator").allocations,
        vec![3_686_400]
    );
    assert_eq!(
        isp_state.lock().expect("isp").refs,
        vec![Isp3dNrRef {
            y_addr: 0x8800_0000,
            y_size: 2_457_600,
            u_addr: 0x8825_8000,
            u_size: 614_400,
            v_addr: 0x882e_e000,
            v_size: 614_400,
        }]
    );
    {
        let video = video_state.lock().expect("video");
        assert_eq!(video.crop_calls, vec![(0, 0, 1280, 720)]);
        assert_eq!(video.main_formats, vec![(1280, 720)]);
        assert_eq!(video.sub_formats, vec![(640, 360)]);
    }
    vi.set_channel_attr(live_attr()).expect("reconfigure VI");
    assert_eq!(
        allocator_state.lock().expect("allocator").allocations.len(),
        1
    );
    assert_eq!(isp_state.lock().expect("isp").refs.len(), 1);
    let video = video_state.lock().expect("video");
    assert_eq!(video.crop_calls.len(), 2);
    assert_eq!(video.main_formats.len(), 2);
    assert_eq!(video.sub_formats.len(), 2);
}

#[test]
fn test_capture_on_allocates_four_slots_and_drains_four_frames() {
    let (mut vi, video_state, allocator_state, _isp_state) = configured_session();
    video_state.lock().expect("video").clear_calls();
    {
        let mut allocator = allocator_state.lock().expect("allocator");
        allocator.allocations.clear();
        allocator.buffers.clear();
    }
    vi.capture_on().expect("capture on");
    let userptrs: Vec<u32> = allocator_state
        .lock()
        .expect("allocator")
        .buffers
        .iter()
        .map(|buffer| buffer.userptr().expect("userptr"))
        .collect();
    assert_eq!(userptrs.len(), 4);
    {
        let allocator = allocator_state.lock().expect("allocator");
        assert_eq!(allocator.allocations, vec![2_306_048; 4]);
    }
    {
        let video = video_state.lock().expect("video");
        assert_eq!(video.request_counts, vec![4]);
        assert_eq!(video.stream_on, 1);
        assert_eq!(video.dequeue_count, 4);
        assert_eq!(video.queue_calls.len(), 8);
        for (index, userptr) in userptrs.iter().enumerate() {
            assert_eq!(
                video.queue_calls[index],
                (index as u32, *userptr, 2_306_048)
            );
            assert_eq!(
                video.queue_calls[4 + index],
                (index as u32, *userptr, 2_306_048)
            );
        }
    }
    assert!(vi.get_frame(Duration::from_secs(1)).is_ok());
}

#[test]
fn test_capture_on_is_idempotent_while_active() {
    let (mut vi, video_state, allocator_state, _isp_state) = configured_session();
    vi.capture_on().expect("capture on");
    let allocations = allocator_state.lock().expect("allocator").allocations.len();
    let requests = video_state.lock().expect("video").request_counts.len();
    let queues = video_state.lock().expect("video").queue_calls.len();
    let streams = video_state.lock().expect("video").stream_on;
    vi.capture_on().expect("second capture on");
    assert_eq!(
        allocator_state.lock().expect("allocator").allocations.len(),
        allocations
    );
    let video = video_state.lock().expect("video");
    assert_eq!(video.request_counts.len(), requests);
    assert_eq!(video.queue_calls.len(), queues);
    assert_eq!(video.stream_on, streams);
}

#[test]
fn test_get_frame_drops_three_startup_frames_then_returns_usable_frame() {
    let (mut vi, video_state, _allocator_state, _isp_state) = configured_session();
    vi.capture_on().expect("capture on");
    video_state.lock().expect("video").clear_calls();
    let frame = vi.get_frame(Duration::from_secs(1)).expect("frame");
    assert_eq!(frame.seq(), 4);
    assert!(frame.timestamp_ms() > 0);
    assert_eq!(frame.main_len(), 1_382_400);
    assert_eq!(frame.sub_len(), 345_600);
    assert_eq!(frame.main()[0], 0);
    assert_eq!(frame.sub()[0], (1_382_400 % 251) as u8);
    assert_eq!(video_state.lock().expect("video").queue_calls.len(), 3);
    drop(frame);
    assert_eq!(video_state.lock().expect("video").queue_calls.len(), 4);
}

#[test]
fn test_frame_clones_requeue_only_on_last_drop() {
    let (mut vi, video_state, _allocator_state, _isp_state) = configured_session();
    vi.capture_on().expect("capture on");
    let frame = vi.get_frame(Duration::from_secs(1)).expect("frame");
    let before = video_state.lock().expect("video").queue_calls.len();
    let clone = frame.clone();
    drop(frame);
    assert_eq!(video_state.lock().expect("video").queue_calls.len(), before);
    drop(clone);
    assert_eq!(
        video_state.lock().expect("video").queue_calls.len(),
        before + 1
    );
}

#[test]
fn test_get_frame_drops_zero_timestamp_frames() {
    let (mut vi, video_state, _allocator_state, _isp_state) = configured_session();
    vi.capture_on().expect("capture on");
    {
        let mut video = video_state.lock().expect("video");
        video.clear_calls();
        video.timestamp_overrides = VecDeque::from([(123, 0), (123, 0), (123, 0), (0, 0)]);
        video.next_timestamp_ms = 1000;
    }
    let frame = vi.get_frame(Duration::from_secs(1)).expect("frame");
    assert_eq!(frame.seq(), 5);
    assert_eq!(frame.timestamp_ms(), 1000);
    assert_eq!(video_state.lock().expect("video").queue_calls.len(), 4);
}

#[test]
fn test_get_frame_retries_eagain_and_eintr() {
    let (mut vi, video_state, _allocator_state, _isp_state) = configured_session();
    vi.capture_on().expect("capture on");
    {
        let mut video = video_state.lock().expect("video");
        video.clear_calls();
        video.dequeue_errors = VecDeque::from([libc::EAGAIN, libc::EINTR]);
    }
    let frame = vi.get_frame(Duration::from_secs(1)).expect("frame");
    assert_eq!(frame.seq(), 4);
    assert!(video_state.lock().expect("video").dequeue_errors.is_empty());
}

#[test]
fn test_get_frame_times_out_without_a_frame() {
    let (mut vi, video_state, _allocator_state, _isp_state) = configured_session();
    vi.capture_on().expect("capture on");
    video_state.lock().expect("video").poll_ready = false;
    match vi.get_frame(Duration::from_millis(2)) {
        Err(ViError::Timeout(_)) => {}
        Err(other) => panic!("unexpected error: {other:?}"),
        Ok(_) => panic!("frame unexpectedly returned"),
    }
}

#[test]
fn test_capture_off_rejects_outstanding_frames_and_restart_reuses_buffers() {
    let (mut vi, video_state, allocator_state, _isp_state) = configured_session();
    vi.capture_on().expect("capture on");
    let first = vi.get_frame(Duration::from_secs(1)).expect("first frame");
    match vi.capture_off() {
        Err(ViError::FramesOutstanding) => {}
        Err(other) => panic!("unexpected error: {other:?}"),
        Ok(()) => panic!("capture_off accepted an outstanding frame"),
    }
    drop(first);
    vi.capture_off().expect("capture off");
    assert_eq!(video_state.lock().expect("video").stream_off, 1);
    vi.capture_off().expect("second capture off");
    assert_eq!(video_state.lock().expect("video").stream_off, 1);
    assert_eq!(video_state.lock().expect("video").request_counts, vec![4]);
    let allocations = allocator_state.lock().expect("allocator").allocations.len();
    let requests = video_state.lock().expect("video").request_counts.len();
    let queues = video_state.lock().expect("video").queue_calls.len();
    let streams = video_state.lock().expect("video").stream_on;
    vi.capture_on().expect("restart capture");
    assert_eq!(
        allocator_state.lock().expect("allocator").allocations.len(),
        allocations
    );
    {
        let video = video_state.lock().expect("video");
        assert_eq!(video.request_counts, vec![4, 4]);
        assert_eq!(video.request_counts.len(), requests + 1);
        assert_eq!(video.queue_calls.len(), queues + 8);
        assert_eq!(video.stream_on, streams + 1);
    }
    let second = vi.get_frame(Duration::from_secs(1)).expect("second frame");
    assert_eq!(second.seq(), 8);
}

#[test]
fn test_vi_drop_without_frames_closes_stream() {
    let (mut vi, video_state, _allocator_state, _isp_state) = configured_session();
    vi.capture_on().expect("capture on");
    drop(vi);
    assert_eq!(video_state.lock().expect("video").stream_off, 1);
}

#[test]
fn test_vi_drop_with_live_frame_defers_close_until_last_clone() {
    let (mut vi, video_state, _allocator_state, _isp_state) = configured_session();
    vi.capture_on().expect("capture on");
    let frame = vi.get_frame(Duration::from_secs(1)).expect("frame");
    let clone = frame.clone();
    drop(vi);
    assert_eq!(video_state.lock().expect("video").stream_off, 0);
    drop(frame);
    assert_eq!(video_state.lock().expect("video").stream_off, 0);
    drop(clone);
    assert_eq!(video_state.lock().expect("video").stream_off, 1);
}

#[test]
fn test_frame_drop_requeue_failure_is_reported_on_next_call() {
    let (mut vi, video_state, _allocator_state, _isp_state) = configured_session();
    vi.capture_on().expect("capture on");
    let frame = vi.get_frame(Duration::from_secs(1)).expect("frame");
    video_state.lock().expect("video").fail_queue = Some(libc::EIO);
    drop(frame);
    match vi.capture_off() {
        Err(ViError::V4l2 { operation, .. }) => assert_eq!(operation, "VIDIOC_QBUF"),
        Err(other) => panic!("unexpected error: {other:?}"),
        Ok(()) => panic!("requeue failure was silently swallowed"),
    }
    assert_eq!(video_state.lock().expect("video").stream_off, 1);
    vi.capture_off().expect("second capture_off after shutdown");
    assert_eq!(video_state.lock().expect("video").stream_off, 1);
}

#[test]
fn test_deferred_requeue_is_retried_on_next_call() {
    let (mut vi, video_state, _allocator_state, _isp_state) = configured_session();
    vi.capture_on().expect("capture on");
    let frame = vi.get_frame(Duration::from_secs(1)).expect("frame");
    video_state.lock().expect("video").fail_queue = Some(libc::EIO);
    drop(frame);
    match vi.get_frame(Duration::from_secs(1)) {
        Err(ViError::V4l2 { operation, .. }) => assert_eq!(operation, "VIDIOC_QBUF"),
        Err(other) => panic!("unexpected error: {other:?}"),
        Ok(_) => panic!("requeue failure was silently swallowed"),
    }
    let before = video_state.lock().expect("video").queue_calls.len();
    video_state.lock().expect("video").fail_queue = None;
    let frame = vi
        .get_frame(Duration::from_secs(1))
        .expect("next call retries the pending requeue");
    assert_eq!(
        video_state.lock().expect("video").queue_calls.len(),
        before + 1
    );
    drop(frame);
}

#[test]
fn test_capture_on_queue_failure_resets_driver() {
    let (mut vi, video_state, _allocator_state, _isp_state) = configured_session();
    video_state.lock().expect("video").fail_queue = Some(libc::EIO);
    match vi.capture_on() {
        Err(ViError::V4l2 { operation, .. }) => assert_eq!(operation, "VIDIOC_QBUF"),
        Err(other) => panic!("unexpected error: {other:?}"),
        Ok(()) => panic!("capture_on unexpectedly succeeded"),
    }
    {
        let video = video_state.lock().expect("video");
        assert_eq!(video.request_counts, vec![4]);
        assert_eq!(video.stream_on, 0);
        assert_eq!(video.stream_off, 1);
    }
    video_state.lock().expect("video").fail_queue = None;
    vi.capture_on().expect("capture on after cleanup");
    assert_eq!(
        video_state.lock().expect("video").request_counts,
        vec![4, 4]
    );
}
#[test]
fn test_abort_stream_off_failure_requires_capture_off_retry() {
    let (mut vi, video_state, _allocator_state, _isp_state) = configured_session();
    {
        let mut video = video_state.lock().expect("video");
        video.dequeue_errors.push_back(libc::EIO);
        video.fail_stream_off = Some(libc::EIO);
    }
    match vi.capture_on() {
        Err(ViError::V4l2 { operation, .. }) => assert_eq!(operation, "VIDIOC_DQBUF"),
        Err(other) => panic!("unexpected error: {other:?}"),
        Ok(()) => panic!("capture_on unexpectedly succeeded"),
    }
    assert_eq!(video_state.lock().expect("video").stream_off, 1);
    match vi.capture_on() {
        Err(ViError::CleanupRequired) => {}
        Err(other) => panic!("unexpected error: {other:?}"),
        Ok(()) => panic!("capture_on ignored an incomplete stop"),
    }
    match vi.set_channel_attr(live_attr()) {
        Err(ViError::CleanupRequired) => {}
        Err(other) => panic!("unexpected error: {other:?}"),
        Ok(()) => panic!("set_channel_attr ran while cleanup was required"),
    }
    match vi.capture_off() {
        Err(ViError::V4l2 { operation, .. }) => assert_eq!(operation, "VIDIOC_STREAMOFF"),
        Err(other) => panic!("unexpected error: {other:?}"),
        Ok(()) => panic!("capture_off ignored a failed stop"),
    }
    assert_eq!(video_state.lock().expect("video").stream_off, 2);
    video_state.lock().expect("video").fail_stream_off = None;
    vi.capture_off().expect("capture_off retries cleanup");
    assert_eq!(video_state.lock().expect("video").stream_off, 3);
    vi.capture_on().expect("capture after cleanup");
}

#[test]
fn test_set_channel_attr_failure_clears_configuration() {
    let (mut vi, video_state, _allocator_state, _isp_state) = configured_session();
    video_state.lock().expect("video").fail_crop = true;
    match vi.set_channel_attr(live_attr()) {
        Err(ViError::V4l2 { operation, .. }) => assert_eq!(operation, "VIDIOC_S_CROP"),
        Err(other) => panic!("unexpected error: {other:?}"),
        Ok(()) => panic!("set_channel_attr unexpectedly succeeded"),
    }
    match vi.capture_on() {
        Err(ViError::NotConfigured) => {}
        Err(other) => panic!("unexpected error: {other:?}"),
        Ok(()) => panic!("capture_on used stale geometry after a failed configure"),
    }
    video_state.lock().expect("video").fail_crop = false;
    vi.set_channel_attr(live_attr()).expect("reconfigure");
    vi.capture_on().expect("capture on after reconfigure");
}

#[test]
fn test_get_frame_waits_while_another_thread_drops_a_frame() {
    let (mut vi, _video_state, _allocator_state, _isp_state) = configured_session();
    vi.capture_on().expect("capture on");
    let mut frames = Vec::new();
    for _ in 0..4 {
        frames.push(vi.get_frame(Duration::from_secs(1)).expect("frame"));
    }
    let handle = thread::spawn(move || vi.get_frame(Duration::from_millis(500)));
    thread::sleep(Duration::from_millis(20));
    drop(frames.remove(0));
    match handle.join() {
        Ok(Ok(frame)) => assert_eq!(frame.seq(), 8),
        Ok(Err(error)) => panic!("get_frame failed while a frame was released: {error:?}"),
        Err(_) => panic!("get_frame thread panicked"),
    }
}

#[test]
fn test_set_channel_attr_rejects_while_capture_active() {
    let (mut vi, _video_state, _allocator_state, _isp_state) = configured_session();
    vi.capture_on().expect("capture on");
    match vi.set_channel_attr(live_attr()) {
        Err(ViError::CaptureActive) => {}
        Err(other) => panic!("unexpected error: {other:?}"),
        Ok(()) => panic!("set_channel_attr accepted while active"),
    }
}

#[test]
fn test_open_with_ports_exposes_isp_diagnostics() {
    let cfg = fixture_cfg(4);
    let (video, _video_state) = FakeVideo::new();
    let (isp, isp_state) = FakeIsp::new();
    isp_state.lock().expect("isp").fail_command = Some((0x4004_4906, libc::EINVAL));
    let (allocator, _allocator_state) = FakeAllocator::new(0x8800_0000);
    let vi = super::open_with_ports(&cfg, Box::new(video), Box::new(isp), Arc::new(allocator))
        .expect("open with diagnostics");
    assert_eq!(vi.isp_diagnostics().len(), 1);
    assert_eq!(
        vi.isp_diagnostics()[0],
        IspDiagnostic {
            module_id: 5,
            command: 0x4004_4906,
            errno: 22,
        }
    );
    let isp = isp_state.lock().expect("isp");
    assert_eq!(isp.sensor.len(), 1);
    assert!(!isp.writes.is_empty());
}

#[test]
fn test_capture_on_reports_allocation_failure() {
    let (mut vi, video_state, allocator_state, _isp_state) = configured_session();
    {
        let mut allocator = allocator_state.lock().expect("allocator");
        allocator.clear();
        allocator.fail_after = Some(0);
    }
    match vi.capture_on() {
        Err(ViError::Ion(IonError::OutOfMemory)) => {}
        Err(other) => panic!("unexpected error: {other:?}"),
        Ok(()) => panic!("capture_on succeeded without buffers"),
    }
    let video = video_state.lock().expect("video");
    assert!(video.request_counts.is_empty());
    assert_eq!(video.stream_on, 0);
}

#[test]
fn test_poll_error_is_reported_not_timed_out() {
    let (mut vi, video_state, _allocator_state, _isp_state) = configured_session();
    vi.capture_on().expect("capture on");
    video_state.lock().expect("video").poll_error = Some(libc::EIO);
    match vi.get_frame(Duration::from_secs(1)) {
        Err(ViError::V4l2 { operation, source }) => {
            assert_eq!(operation, "poll");
            assert_eq!(source.raw_os_error(), Some(libc::EIO));
        }
        Err(other) => panic!("unexpected error: {other:?}"),
        Ok(_) => panic!("poll error was masked by a frame"),
    }
}

#[test]
fn test_validate_failure_requeues_lost_slot_on_next_call() {
    let (mut vi, video_state, _allocator_state, _isp_state) = configured_session();
    vi.capture_on().expect("capture on");
    video_state.lock().expect("video").clear_calls();
    video_state.lock().expect("video").corrupt_userptr_once = true;
    let index = match vi.get_frame(Duration::from_secs(1)) {
        Err(ViError::UnexpectedBuffer { index }) => index,
        Err(other) => panic!("unexpected error: {other:?}"),
        Ok(_) => panic!("invalid buffer was accepted"),
    };
    assert_eq!(video_state.lock().expect("video").queue_calls.len(), 0);
    let frame = vi
        .get_frame(Duration::from_secs(1))
        .expect("frame after retry");
    assert!(
        video_state
            .lock()
            .expect("video")
            .queue_calls
            .iter()
            .any(|(slot, _, _)| *slot == index)
    );
    drop(frame);
}

fn assert_send_sync<T: Send + Sync>() {}

#[test]
fn test_vi_frame_is_send_and_sync() {
    assert_send_sync::<ViFrame>();
}

#[test]
fn test_vi_frame_physical_addresses_follow_main_sub_offsets() {
    let (mut vi, _video_state, _allocator_state, _isp_state) = configured_session();
    vi.capture_on().expect("capture on");
    let frame = vi.get_frame(Duration::from_secs(1)).expect("frame");
    let main = frame.phys_at(0).expect("main physical address");
    let sub = frame
        .phys_at(frame.main_len())
        .expect("sub physical address");
    assert_ne!(main, 0);
    assert_eq!(
        sub,
        main.checked_add(u32::try_from(frame.main_len()).expect("main len fits"))
            .expect("sub address fits")
    );
    assert!(frame.phys_at(usize::MAX).is_none());
}

#[test]
fn test_userptr_address_overflow_is_rejected() {
    assert_eq!(
        super::userptr_from_address(0x7000_0000).expect("fits 32 bits"),
        0x7000_0000
    );
    if usize::BITS > 32 {
        assert!(matches!(
            super::userptr_from_address(usize::MAX),
            Err(ViError::InvalidGeometry(_))
        ));
    }
}
#[test]
fn test_validate_failure_does_not_park_a_leased_slot() {
    let (mut vi, video_state, _allocator_state, _isp_state) = configured_session();
    vi.capture_on().expect("capture on");
    let frame = vi.get_frame(Duration::from_secs(1)).expect("leased frame");
    video_state.lock().expect("video").clear_calls();
    // Slot 3 holds the leased frame; a bogus dequeued index for it must not
    // schedule a requeue while the lease is still alive.
    video_state
        .lock()
        .expect("video")
        .queued
        .push_front((3, 0, 0));
    match vi.get_frame(Duration::from_secs(1)) {
        Err(ViError::UnexpectedBuffer { index: 3 }) => {}
        Err(other) => panic!("unexpected error: {other:?}"),
        Ok(_) => panic!("buffer for a leased slot was accepted"),
    }
    drop(frame);
    assert_eq!(
        video_state
            .lock()
            .expect("video")
            .queue_calls
            .iter()
            .filter(|(slot, _, _)| *slot == 3)
            .count(),
        1
    );
    vi.capture_off().expect("capture off");
    assert_eq!(
        video_state
            .lock()
            .expect("video")
            .queue_calls
            .iter()
            .filter(|(slot, _, _)| *slot == 3)
            .count(),
        1
    );
}

#[test]
fn test_vi_is_send_and_sync() {
    fn assert_send<T: Send>() {}
    fn assert_sync<T: Sync>() {}
    assert_send::<Vi>();
    assert_sync::<Vi>();
}

#[test]
fn test_vi_clone_keeps_capture_until_last_handle_drops() {
    let (mut vi, video_state, _allocator_state, _isp_state) = configured_session();
    vi.capture_on().expect("capture on");
    let second = vi.clone();
    drop(vi);
    assert_eq!(video_state.lock().expect("video").stream_off, 0);
    drop(second);
    assert_eq!(video_state.lock().expect("video").stream_off, 1);
}

#[test]
fn test_vi_clone_with_live_frame_closes_on_last_handle_and_frame_drop() {
    let (mut vi, video_state, _allocator_state, _isp_state) = configured_session();
    vi.capture_on().expect("capture on");
    let frame = vi.get_frame(Duration::from_secs(1)).expect("frame");
    let second = vi.clone();
    drop(vi);
    assert_eq!(video_state.lock().expect("video").stream_off, 0);
    drop(second);
    assert_eq!(video_state.lock().expect("video").stream_off, 0);
    drop(frame);
    assert_eq!(video_state.lock().expect("video").stream_off, 1);
}

#[test]
fn test_set_flip_mirror_sends_expected_payload() {
    let (mut vi, _video_state, _allocator_state, isp_state) = configured_session();
    vi.set_flip_mirror(true, false).expect("set flip mirror");
    assert_eq!(
        isp_state.lock().expect("isp").flip_mirror,
        vec![IspFlipMirror {
            flip_en: 1,
            mirror_en: 0,
        }]
    );
}

#[test]
fn test_vi_isp_controls_reject_out_of_range_values() {
    let (mut vi, _video_state, _allocator_state, isp_state) = open_session();
    let before = isp_state.lock().expect("isp").writes.len();
    assert!(matches!(
        vi.set_isp_effect(IspEffect::Hue, 51),
        Err(ViError::Isp(IspError::ControlRejected(_)))
    ));
    assert!(matches!(
        vi.set_isp_blc(101),
        Err(ViError::Isp(IspError::ControlRejected(_)))
    ));
    assert!(matches!(
        vi.set_isp_wb_type(2),
        Err(ViError::Isp(IspError::ControlRejected(_)))
    ));
    assert!(matches!(
        vi.set_isp_power_hz(49),
        Err(ViError::Isp(IspError::ControlRejected(_)))
    ));
    assert!(matches!(
        vi.set_isp_style_id(256),
        Err(ViError::Isp(IspError::ControlRejected(_)))
    ));
    // Every rejection happens before any driver ioctl.
    assert_eq!(isp_state.lock().expect("isp").writes.len(), before);
}

#[test]
fn test_vi_set_day_night_mode_requires_night_subfile() {
    let (mut vi, _video_state, _allocator_state, _isp_state) = open_session();
    // fixture_cfg ships only the day subfile.
    assert!(matches!(
        vi.set_day_night_mode(true),
        Err(ViError::Isp(IspError::MissingSubfile { subfile_id: 1 }))
    ));
}

#[test]
fn test_vi_set_isp_blc_delegates_manual_offset_write() {
    let (mut vi, _video_state, _allocator_state, isp_state) = open_session();
    let mut profile = vec![0u8; 182];
    profile[0] = 1; // blc_mode = linkage; the control path must overwrite it.
    isp_state
        .lock()
        .expect("isp")
        .reads
        .insert(AK_ISP_VP_GET_BLC, profile);
    vi.set_isp_blc(10).expect("BLC level 10");
    // Module 0's startup BB write shares the SET_BLC command; the control
    // write is the last one.
    let writes = isp_state.lock().expect("isp").writes.clone();
    let blc = writes
        .iter()
        .rev()
        .find(|(command, _)| *command == AK_ISP_VP_SET_BLC)
        .expect("BLC control write")
        .1
        .clone();
    // offset = 10*512/50 = 102 in every manual black-level offset field;
    // m_blc starts at byte 2 with the offsets at +10 and +16 inside it.
    assert_eq!(blc[0..2], [0, 0]); // blc_mode = manual
    assert_eq!(blc[2..4], [1, 0]); // black_level_enable = 1
    assert_eq!(i16::from_le_bytes([blc[12], blc[13]]), 102);
    assert_eq!(i16::from_le_bytes([blc[18], blc[19]]), 102);
}
