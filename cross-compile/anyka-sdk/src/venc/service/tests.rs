use std::any::Any;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use super::*;
use crate::h264::job::EncoderConfig;
use crate::h264::rc::RcConfig;
use crate::venc::hantro::HantroInput;

#[derive(Default)]
struct FakeSourceState {
    starts: usize,
    stops: usize,
}

struct FakeSource {
    state: Arc<Mutex<FakeSourceState>>,
    frames: Receiver<SourceFrame>,
}

impl FrameSource for FakeSource {
    fn start(&mut self) -> Result<(), VencError> {
        self.state.lock().expect("source state").starts += 1;
        Ok(())
    }

    fn next_frame(&mut self, timeout: Duration) -> Result<Option<SourceFrame>, VencError> {
        match self.frames.recv_timeout(timeout) {
            Ok(frame) => Ok(Some(frame)),
            Err(mpsc::RecvTimeoutError::Timeout) | Err(mpsc::RecvTimeoutError::Disconnected) => {
                Ok(None)
            }
        }
    }

    fn stop(&mut self) -> Result<(), VencError> {
        self.state.lock().expect("source state").stops += 1;
        Ok(())
    }
}

#[derive(Default)]
struct FakeBackendState {
    input_sizes: Vec<usize>,
    encodes: Vec<(usize, u32, usize)>,
}

struct EncodeGate {
    entered: SyncSender<usize>,
    release: Receiver<usize>,
}

struct FakeBackend {
    state: Arc<Mutex<FakeBackendState>>,
    gate: Option<EncodeGate>,
}

impl FakeBackend {
    fn new(state: Arc<Mutex<FakeBackendState>>) -> Self {
        Self { state, gate: None }
    }
}

impl EncodeBackend for FakeBackend {
    fn create_session(&mut self, spec: &EncoderSpec) -> Result<usize, VencError> {
        let row = if spec.video.input_row_length != 0 {
            spec.video.input_row_length
        } else {
            spec.video.width
        };
        let input_bytes = crate::h264::registers::input_bytes(row, spec.video.height);
        self.state
            .lock()
            .map_err(|_| VencError::LockPoisoned)?
            .input_sizes
            .push(input_bytes);
        Ok(input_bytes)
    }

    fn encode_frame(
        &mut self,
        session: usize,
        input: HantroInput,
        _timeout: Duration,
    ) -> Result<EncodedPayload, VencError> {
        self.state
            .lock()
            .map_err(|_| VencError::LockPoisoned)?
            .encodes
            .push((session, input.phys(), input.len()));
        if let Some(gate) = self.gate.as_mut() {
            let _ = gate.entered.send(session);
            let _ = gate.release.recv_timeout(Duration::from_secs(2));
        }
        Ok(EncodedPayload {
            data: vec![session as u8],
            intra: false,
        })
    }
}

struct DropCounter {
    count: Arc<AtomicUsize>,
}

impl Drop for DropCounter {
    fn drop(&mut self) {
        self.count.fetch_add(1, Ordering::SeqCst);
    }
}

fn spec(channel: VideoChannel, width: u32, height: u32) -> EncoderSpec {
    EncoderSpec {
        channel,
        video: EncoderConfig {
            width,
            height,
            ..EncoderConfig::default()
        },
        rc: RcConfig {
            width,
            height,
            ..RcConfig::default()
        },
    }
}

fn frame(
    main_phys: u32,
    main_len: usize,
    sub_phys: u32,
    sub_len: usize,
    timestamp_ms: u64,
    sequence: u64,
    guard: Option<Arc<dyn Any + Send + Sync>>,
) -> SourceFrame {
    SourceFrame {
        main_phys: Some(main_phys),
        sub_phys: Some(sub_phys),
        main_len,
        sub_len,
        timestamp_ms,
        sequence,
        _guard: guard,
    }
}

fn wait_for_counter(counter: &AtomicUsize, expected: usize) {
    let deadline = Instant::now() + Duration::from_secs(1);
    while counter.load(Ordering::SeqCst) != expected {
        assert!(
            Instant::now() < deadline,
            "drop counter stuck at {}",
            counter.load(Ordering::SeqCst)
        );
        std::thread::sleep(Duration::from_millis(1));
    }
}

#[test]
fn test_start_rejects_empty_specs_without_starting_capture() {
    let (source_tx, source_rx) = mpsc::channel();
    let source_state = Arc::new(Mutex::new(FakeSourceState::default()));
    let source = FakeSource {
        state: Arc::clone(&source_state),
        frames: source_rx,
    };
    let backend_state = Arc::new(Mutex::new(FakeBackendState::default()));
    let backend = FakeBackend::new(Arc::clone(&backend_state));
    let result = VencService::start_with_parts(Box::new(source), Box::new(backend), Vec::new());
    assert!(matches!(result, Err(VencError::NoEncoders)));
    assert_eq!(source_state.lock().expect("source state").starts, 0);
    assert!(
        backend_state
            .lock()
            .expect("backend state")
            .input_sizes
            .is_empty()
    );
    drop(source_tx);
}

#[test]
fn test_start_encodes_main_and_sub_with_zero_copy_input() {
    let (source_tx, source_rx) = mpsc::channel();
    let source_state = Arc::new(Mutex::new(FakeSourceState::default()));
    let source = FakeSource {
        state: Arc::clone(&source_state),
        frames: source_rx,
    };
    let backend_state = Arc::new(Mutex::new(FakeBackendState::default()));
    let backend = FakeBackend::new(Arc::clone(&backend_state));
    let (mut service, streams) = VencService::start_with_parts(
        Box::new(source),
        Box::new(backend),
        vec![
            spec(VideoChannel::Main, 16, 8),
            spec(VideoChannel::Sub, 8, 8),
        ],
    )
    .expect("start service");
    assert_eq!(streams.len(), 2);
    assert_eq!(streams[0].id(), EncoderId(0));
    assert_eq!(streams[0].channel(), VideoChannel::Main);
    assert_eq!(streams[1].id(), EncoderId(1));
    assert_eq!(streams[1].channel(), VideoChannel::Sub);

    source_tx
        .send(frame(0x1000, 192, 0x2000, 96, 111, 9, None))
        .expect("send frame");
    let main_frame = streams[0]
        .recv_timeout(Duration::from_secs(1))
        .expect("main frame");
    let sub_frame = streams[1]
        .recv_timeout(Duration::from_secs(1))
        .expect("sub frame");

    assert_eq!(main_frame.data(), &[0]);
    assert_eq!(main_frame.timestamp_ms(), 111);
    assert_eq!(main_frame.sequence(), 9);
    assert!(!main_frame.is_intra());
    assert_eq!(main_frame.channel(), VideoChannel::Main);
    assert_eq!(sub_frame.data(), &[1]);
    assert_eq!(sub_frame.channel(), VideoChannel::Sub);
    {
        let backend = backend_state.lock().expect("backend state");
        assert_eq!(backend.input_sizes, vec![192, 96]);
        assert_eq!(backend.encodes.len(), 2);
        assert!(backend.encodes.contains(&(0, 0x1000, 192)));
        assert!(backend.encodes.contains(&(1, 0x2000, 96)));
    }

    service.stop().expect("stop service");
    assert_eq!(source_state.lock().expect("source state").starts, 1);
    assert_eq!(source_state.lock().expect("source state").stops, 1);
    assert!(matches!(
        streams[0].recv_timeout(Duration::from_millis(10)),
        Err(VencError::StreamClosed)
    ));
    drop(source_tx);
}

#[test]
fn test_frame_lease_survives_until_last_encoder_finishes() {
    let (source_tx, source_rx) = mpsc::channel();
    let source_state = Arc::new(Mutex::new(FakeSourceState::default()));
    let source = FakeSource {
        state: Arc::clone(&source_state),
        frames: source_rx,
    };
    let (entered_tx, entered_rx) = mpsc::sync_channel(2);
    let (release_tx, release_rx) = mpsc::channel();
    let backend_state = Arc::new(Mutex::new(FakeBackendState::default()));
    let backend = FakeBackend {
        state: Arc::clone(&backend_state),
        gate: Some(EncodeGate {
            entered: entered_tx,
            release: release_rx,
        }),
    };
    let dropped = Arc::new(AtomicUsize::new(0));
    let guard: Arc<dyn Any + Send + Sync> = Arc::new(DropCounter {
        count: Arc::clone(&dropped),
    });
    let (mut service, streams) = VencService::start_with_parts(
        Box::new(source),
        Box::new(backend),
        vec![
            spec(VideoChannel::Main, 16, 8),
            spec(VideoChannel::Sub, 8, 8),
        ],
    )
    .expect("start service");

    source_tx
        .send(frame(0x1000, 192, 0x2000, 96, 1, 1, Some(guard)))
        .expect("send frame");
    assert_eq!(
        entered_rx
            .recv_timeout(Duration::from_secs(1))
            .expect("first encode"),
        0
    );
    assert_eq!(dropped.load(Ordering::SeqCst), 0);
    release_tx.send(0).expect("release first");
    assert_eq!(
        entered_rx
            .recv_timeout(Duration::from_secs(1))
            .expect("second encode"),
        1
    );
    assert_eq!(dropped.load(Ordering::SeqCst), 0);
    release_tx.send(1).expect("release second");

    assert!(streams[0].recv_timeout(Duration::from_secs(1)).is_ok());
    assert!(streams[1].recv_timeout(Duration::from_secs(1)).is_ok());
    wait_for_counter(&dropped, 1);
    service.stop().expect("stop service");
    drop(source_tx);
}

#[test]
fn test_stop_without_frames_closes_streams_and_stops_source() {
    let (source_tx, source_rx) = mpsc::channel();
    let source_state = Arc::new(Mutex::new(FakeSourceState::default()));
    let source = FakeSource {
        state: Arc::clone(&source_state),
        frames: source_rx,
    };
    let backend_state = Arc::new(Mutex::new(FakeBackendState::default()));
    let backend = FakeBackend::new(Arc::clone(&backend_state));
    let (mut service, streams) = VencService::start_with_parts(
        Box::new(source),
        Box::new(backend),
        vec![spec(VideoChannel::Main, 16, 8)],
    )
    .expect("start service");
    assert_eq!(source_state.lock().expect("source state").starts, 1);
    service.stop().expect("stop service");
    assert_eq!(source_state.lock().expect("source state").stops, 1);
    assert!(matches!(
        streams[0].recv_timeout(Duration::from_millis(10)),
        Err(VencError::StreamClosed)
    ));
    service.stop().expect("second stop is a no-op");
    assert_eq!(source_state.lock().expect("source state").stops, 1);
    drop(source_tx);
}

fn assert_send_sync<T: Send + Sync>() {}

#[test]
fn test_stream_handles_and_service_are_thread_safe() {
    assert_send_sync::<VencStream>();
    assert_send_sync::<VencService>();
}
