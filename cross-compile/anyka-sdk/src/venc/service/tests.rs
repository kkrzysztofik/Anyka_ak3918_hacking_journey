use std::any::Any;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, Sender, SyncSender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use super::*;
use crate::h264::job::{EncoderConfig, EncoderError};
use crate::h264::rc::RcConfig;
use crate::h264::registers::H8290Status;
use crate::venc::hantro::{HantroError, HantroInput};

#[derive(Default)]
struct FakeSourceState {
    starts: usize,
    stops: usize,
    fail_capture: bool,
    panic_capture: bool,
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
        {
            let state = self.state.lock().expect("source state");
            if state.panic_capture {
                panic!("fake source panic");
            }
            if state.fail_capture {
                return Err(VencError::WorkerFailed("capture failed in test".into()));
            }
        }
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

#[derive(Debug, Clone, PartialEq, Eq)]
enum FakeEvent {
    RequestIntra(usize),
    Reconfigure(usize),
    Encode(usize),
}

#[derive(Default)]
struct FakeBackendState {
    input_sizes: Vec<usize>,
    live_sessions: Vec<bool>,
    encodes: Vec<(usize, u32, usize)>,
    request_intra: Vec<usize>,
    reconfigure: Vec<(usize, RcConfig)>,
    destroyed: Vec<usize>,
    events: Vec<FakeEvent>,
    intra_pending: bool,
    reject_reconfigure: bool,
    fail_encode: bool,
    buffer_full_remaining: usize,
    panic_encode: bool,
}

struct EncodeGate {
    entered: SyncSender<usize>,
    release: Receiver<usize>,
}

struct FakeBackend {
    state: Arc<Mutex<FakeBackendState>>,
    gate: Option<EncodeGate>,
    reconfigure_gate: Option<EncodeGate>,
    create_gate: Option<EncodeGate>,
    block_create_at: Option<usize>,
    create_calls: usize,
}

impl FakeBackend {
    fn new(state: Arc<Mutex<FakeBackendState>>) -> Self {
        Self {
            state,
            gate: None,
            reconfigure_gate: None,
            create_gate: None,
            block_create_at: None,
            create_calls: 0,
        }
    }
}

impl EncodeBackend for FakeBackend {
    fn create_session(&mut self, slot: usize, spec: &EncoderSpec) -> Result<usize, VencError> {
        self.create_calls += 1;
        let call = self.create_calls;
        let row = if spec.video.input_row_length != 0 {
            spec.video.input_row_length
        } else {
            spec.video.width
        };
        let input_bytes = crate::h264::registers::input_bytes(row, spec.video.height);
        {
            let mut state = self.state.lock().map_err(|_| VencError::LockPoisoned)?;
            if state.live_sessions.get(slot).copied().unwrap_or(false) {
                return Err(VencError::WorkerFailed(format!(
                    "fake session {slot} is already live"
                )));
            }
            if state.input_sizes.len() <= slot {
                state.input_sizes.resize(slot + 1, 0);
            }
            if state.live_sessions.len() <= slot {
                state.live_sessions.resize(slot + 1, false);
            }
            state.input_sizes[slot] = input_bytes;
            state.live_sessions[slot] = true;
        }
        if self.block_create_at == Some(call)
            && let Some(gate) = self.create_gate.as_mut()
        {
            let _ = gate.entered.send(slot);
            let _ = gate.release.recv();
        }
        Ok(input_bytes)
    }

    fn encode_frame(
        &mut self,
        session: usize,
        input: HantroInput,
        _timeout: Duration,
    ) -> Result<EncodedPayload, VencError> {
        let (intra, panic_encode) = {
            let mut state = self.state.lock().map_err(|_| VencError::LockPoisoned)?;
            if !state.live_sessions.get(session).copied().unwrap_or(false) {
                return Err(VencError::UnknownEncoder(EncoderId(session)));
            }
            state.encodes.push((session, input.phys(), input.len()));
            state.events.push(FakeEvent::Encode(session));
            if state.buffer_full_remaining > 0 {
                state.buffer_full_remaining -= 1;
                return Err(VencError::Backend(HantroError::Status(
                    H8290Status::BufferFull,
                )));
            }
            if state.fail_encode {
                return Err(VencError::Backend(HantroError::UnexpectedAsicId(0)));
            }
            let intra = state.intra_pending;
            state.intra_pending = false;
            (intra, state.panic_encode)
        };
        if panic_encode {
            panic!("fake backend panic");
        }
        if let Some(gate) = self.gate.as_mut() {
            let _ = gate.entered.send(session);
            let _ = gate.release.recv_timeout(Duration::from_secs(2));
        }
        Ok(EncodedPayload {
            data: vec![session as u8],
            intra,
        })
    }

    fn request_intra(&mut self, session: usize) {
        let mut state = self.state.lock().expect("backend state");
        state.request_intra.push(session);
        state.events.push(FakeEvent::RequestIntra(session));
        state.intra_pending = true;
    }

    fn reconfigure(&mut self, session: usize, rc: RcConfig) -> Result<(), VencError> {
        let reject = {
            let mut state = self.state.lock().expect("backend state");
            state.reconfigure.push((session, rc));
            state.events.push(FakeEvent::Reconfigure(session));
            state.reject_reconfigure
        };
        if let Some(gate) = self.reconfigure_gate.as_mut() {
            let _ = gate.entered.send(session);
            let _ = gate.release.recv_timeout(Duration::from_secs(2));
        }
        if reject {
            return Err(VencError::Backend(HantroError::UnexpectedAsicId(0)));
        }
        Ok(())
    }

    fn destroy_session(&mut self, session: usize) -> Result<(), VencError> {
        let mut state = self.state.lock().map_err(|_| VencError::LockPoisoned)?;
        if let Some(live) = state.live_sessions.get_mut(session) {
            *live = false;
        }
        state.destroyed.push(session);
        Ok(())
    }
}

struct DropCounter {
    count: Arc<AtomicUsize>,
}

struct LiveCounter {
    live: Arc<AtomicUsize>,
}

impl Drop for LiveCounter {
    fn drop(&mut self) {
        self.live.fetch_sub(1, Ordering::SeqCst);
    }
}

impl Drop for DropCounter {
    fn drop(&mut self) {
        self.count.fetch_add(1, Ordering::SeqCst);
    }
}

const TEST_MAIN: Resolution = Resolution {
    width: 16,
    height: 8,
};
const TEST_SUB: Resolution = Resolution {
    width: 8,
    height: 8,
};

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
        _guard: None,
        _test_guard: guard,
    }
}

fn tracked_frame(live: &Arc<AtomicUsize>, sequence: u64) -> SourceFrame {
    live.fetch_add(1, Ordering::SeqCst);
    let guard: Arc<dyn Any + Send + Sync> = Arc::new(LiveCounter {
        live: Arc::clone(live),
    });
    frame(0x1000, 192, 0x2000, 96, sequence, sequence, Some(guard))
}

fn wait_until(mut predicate: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(1);
    while !predicate() {
        assert!(Instant::now() < deadline, "condition not reached");
        thread::sleep(Duration::from_millis(1));
    }
}

fn fill_output_queue(
    source_tx: &Sender<SourceFrame>,
    stream: &VencStream,
    backend_state: &Arc<Mutex<FakeBackendState>>,
) {
    for sequence in 1..=OUTPUT_QUEUE_CAPACITY {
        source_tx
            .send(frame(
                0x1000,
                192,
                0x2000,
                96,
                sequence as u64,
                sequence as u64,
                None,
            ))
            .expect("send fill frame");
        wait_until(|| {
            let state = stream.shared.state.lock().expect("service state");
            state.streams[0].output.len() == sequence
        });
    }
    for sequence in 5..=10 {
        source_tx
            .send(frame(0x1000, 192, 0x2000, 96, sequence, sequence, None))
            .expect("send overflow frame");
    }
    wait_until(|| {
        let state = stream.shared.state.lock().expect("service state");
        state.streams[0].dropped_frames == 6
    });
    let state = stream.shared.state.lock().expect("service state");
    assert_eq!(state.streams[0].output.len(), OUTPUT_QUEUE_CAPACITY);
    assert!(state.streams[0].input.is_empty());
    assert_eq!(
        backend_state.lock().expect("backend state").encodes.len(),
        OUTPUT_QUEUE_CAPACITY
    );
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
    let result = VencService::start_with_parts(
        Box::new(source),
        Box::new(backend),
        Vec::new(),
        TEST_MAIN,
        TEST_SUB,
    );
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
        TEST_MAIN,
        TEST_SUB,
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
        reconfigure_gate: None,
        create_gate: None,
        block_create_at: None,
        create_calls: 0,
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
        TEST_MAIN,
        TEST_SUB,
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

/// A source that returns immediately with no frame, like shared-mode capture
/// while VI capture is off. The worker must pace these idle polls itself.
struct ImmediateIdleSource {
    polls: Arc<AtomicUsize>,
}

impl FrameSource for ImmediateIdleSource {
    fn start(&mut self) -> Result<(), VencError> {
        Ok(())
    }

    fn next_frame(&mut self, _timeout: Duration) -> Result<Option<SourceFrame>, VencError> {
        self.polls.fetch_add(1, Ordering::SeqCst);
        Ok(None)
    }

    fn stop(&mut self) -> Result<(), VencError> {
        Ok(())
    }
}

#[test]
fn test_shared_capture_idle_poll_is_paced() {
    let polls = Arc::new(AtomicUsize::new(0));
    let source = ImmediateIdleSource {
        polls: Arc::clone(&polls),
    };
    let backend_state = Arc::new(Mutex::new(FakeBackendState::default()));
    let backend = FakeBackend::new(Arc::clone(&backend_state));
    let (mut service, _streams) = VencService::start_shared_with_parts(
        Box::new(source),
        Box::new(backend),
        vec![spec(VideoChannel::Main, 16, 8)],
        TEST_MAIN,
        TEST_SUB,
    )
    .expect("start shared service");
    thread::sleep(Duration::from_millis(150));
    let count = polls.load(Ordering::SeqCst);
    service.stop().expect("stop service");
    assert!(count >= 1, "capture worker must poll at least once");
    assert!(
        count <= 5,
        "idle polling must be paced by the poll timeout, got {count} polls in 150ms"
    );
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
        TEST_MAIN,
        TEST_SUB,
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

#[test]
fn test_request_intra_applies_to_next_frame() {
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
        TEST_MAIN,
        TEST_SUB,
    )
    .expect("start service");
    streams[0].request_intra().expect("request intra");
    source_tx
        .send(frame(0x1000, 192, 0x2000, 96, 1, 1, None))
        .expect("send frame");
    let frame = streams[0]
        .recv_timeout(Duration::from_secs(1))
        .expect("encoded frame");
    assert!(frame.is_intra());
    let backend = backend_state.lock().expect("backend state");
    assert_eq!(backend.request_intra, vec![0]);
    assert_eq!(
        backend.events,
        vec![FakeEvent::RequestIntra(0), FakeEvent::Encode(0)]
    );
    service.stop().expect("stop service");
    drop(source_tx);
}

#[test]
fn test_reconfigure_is_synchronous_and_precedes_next_frame() {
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
        TEST_MAIN,
        TEST_SUB,
    )
    .expect("start service");
    let rc = RcConfig {
        gop_len: 17,
        bitrate: 123_456,
        ..RcConfig::default()
    };
    streams[0].reconfigure(rc).expect("reconfigure");
    source_tx
        .send(frame(0x1000, 192, 0x2000, 96, 2, 2, None))
        .expect("send frame");
    let _ = streams[0]
        .recv_timeout(Duration::from_secs(1))
        .expect("encoded frame");
    let backend = backend_state.lock().expect("backend state");
    assert_eq!(backend.reconfigure, vec![(0, rc)]);
    assert_eq!(
        backend.events,
        vec![FakeEvent::Reconfigure(0), FakeEvent::Encode(0)]
    );
    drop(backend);
    service.stop().expect("stop service");
    drop(source_tx);
}

#[test]
fn test_rejected_reconfigure_returns_error_without_stopping_stream() {
    let (source_tx, source_rx) = mpsc::channel();
    let source_state = Arc::new(Mutex::new(FakeSourceState::default()));
    let source = FakeSource {
        state: Arc::clone(&source_state),
        frames: source_rx,
    };
    let backend_state = Arc::new(Mutex::new(FakeBackendState::default()));
    backend_state
        .lock()
        .expect("backend state")
        .reject_reconfigure = true;
    let backend = FakeBackend::new(Arc::clone(&backend_state));
    let (mut service, streams) = VencService::start_with_parts(
        Box::new(source),
        Box::new(backend),
        vec![spec(VideoChannel::Main, 16, 8)],
        TEST_MAIN,
        TEST_SUB,
    )
    .expect("start service");
    let result = streams[0].reconfigure(RcConfig::default());
    assert!(matches!(result, Err(VencError::Backend(_))));
    source_tx
        .send(frame(0x1000, 192, 0x2000, 96, 3, 3, None))
        .expect("send frame");
    let frame = streams[0]
        .recv_timeout(Duration::from_secs(1))
        .expect("stream still encodes");
    assert_eq!(frame.sequence(), 3);
    service.stop().expect("stop service");
    drop(source_tx);
}

#[test]
fn test_input_overflow_keeps_oldest_and_counts_drops() {
    let shared = ServiceShared::new(vec![StreamState {
        channel: VideoChannel::Main,
        input_bytes: 192,
        input: VecDeque::new(),
        output: VecDeque::new(),
        dropped_frames: 0,
        retired: false,
    }]);
    for sequence in 1..=3 {
        shared.dispatch(frame(0x1000, 192, 0x2000, 96, sequence, sequence, None));
    }
    let state = shared.state.lock().expect("service state");
    let sequences: Vec<u64> = state.streams[0]
        .input
        .iter()
        .map(|queued| queued.sequence)
        .collect();
    assert_eq!(sequences, vec![1, 2]);
    assert_eq!(state.streams[0].dropped_frames, 1);
}

#[test]
fn test_output_backpressure_skips_full_stream_and_counts_input_drops() {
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
        TEST_MAIN,
        TEST_SUB,
    )
    .expect("start service");
    fill_output_queue(&source_tx, &streams[0], &backend_state);
    {
        let state = streams[0].shared.state.lock().expect("service state");
        assert_eq!(state.streams[0].output.len(), OUTPUT_QUEUE_CAPACITY);
        assert!(state.streams[0].dropped_frames > 0);
    }
    let first = streams[0]
        .try_recv()
        .expect("try recv")
        .expect("queued frame");
    assert_eq!(first.sequence(), 1);
    for expected in 2..=4 {
        let frame = streams[0]
            .recv_timeout(Duration::from_secs(1))
            .expect("frame after output space frees");
        assert_eq!(frame.sequence(), expected);
    }
    source_tx
        .send(frame(0x1000, 192, 0x2000, 96, 11, 11, None))
        .expect("send recovery frame");
    let resumed = streams[0]
        .recv_timeout(Duration::from_secs(1))
        .expect("stream resumes after queue drains");
    assert_eq!(resumed.sequence(), 11);
    service.stop().expect("stop under backpressure");
    drop(source_tx);
}

#[test]
fn test_fatal_backend_error_reaches_streams_and_stop() {
    let (source_tx, source_rx) = mpsc::channel();
    let source_state = Arc::new(Mutex::new(FakeSourceState::default()));
    let source = FakeSource {
        state: Arc::clone(&source_state),
        frames: source_rx,
    };
    let backend_state = Arc::new(Mutex::new(FakeBackendState::default()));
    backend_state.lock().expect("backend state").fail_encode = true;
    let backend = FakeBackend::new(Arc::clone(&backend_state));
    let (mut service, streams) = VencService::start_with_parts(
        Box::new(source),
        Box::new(backend),
        vec![
            spec(VideoChannel::Main, 16, 8),
            spec(VideoChannel::Sub, 8, 8),
        ],
        TEST_MAIN,
        TEST_SUB,
    )
    .expect("start service");
    source_tx
        .send(frame(0x1000, 192, 0x2000, 96, 4, 4, None))
        .expect("send frame");
    assert!(matches!(
        streams[0].recv_timeout(Duration::from_secs(1)),
        Err(VencError::WorkerFailed(_))
    ));
    assert!(matches!(
        streams[1].recv_timeout(Duration::from_secs(1)),
        Err(VencError::WorkerFailed(_))
    ));
    assert!(matches!(
        service.stop(),
        Err(VencError::Backend(HantroError::UnexpectedAsicId(0)))
    ));
    assert!(matches!(
        streams[0].recv_timeout(Duration::from_millis(10)),
        Err(VencError::StreamClosed)
    ));
    assert!(matches!(
        streams[1].request_intra(),
        Err(VencError::StreamClosed)
    ));
    drop(source_tx);
}

#[test]
fn test_drop_service_stops_source_and_closes_streams() {
    let (source_tx, source_rx) = mpsc::channel();
    let source_state = Arc::new(Mutex::new(FakeSourceState::default()));
    let source = FakeSource {
        state: Arc::clone(&source_state),
        frames: source_rx,
    };
    let backend_state = Arc::new(Mutex::new(FakeBackendState::default()));
    let backend = FakeBackend::new(Arc::clone(&backend_state));
    let (service, streams) = VencService::start_with_parts(
        Box::new(source),
        Box::new(backend),
        vec![spec(VideoChannel::Main, 16, 8)],
        TEST_MAIN,
        TEST_SUB,
    )
    .expect("start service");
    drop(service);
    assert_eq!(source_state.lock().expect("source state").stops, 1);
    assert!(matches!(
        streams[0].recv_timeout(Duration::from_millis(10)),
        Err(VencError::StreamClosed)
    ));
    drop(source_tx);
}

#[test]
fn test_reconfigure_succeeds_while_output_queue_is_full() {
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
        TEST_MAIN,
        TEST_SUB,
    )
    .expect("start service");
    fill_output_queue(&source_tx, &streams[0], &backend_state);
    let rc = RcConfig {
        gop_len: 17,
        bitrate: 123_456,
        ..RcConfig::default()
    };
    streams[0]
        .reconfigure(rc)
        .expect("reconfigure while output is full");
    wait_until(|| {
        let backend = backend_state.lock().expect("backend state");
        backend.reconfigure == vec![(0, rc)]
    });
    streams[0]
        .request_intra()
        .expect("intra request while output is full");
    wait_until(|| {
        let backend = backend_state.lock().expect("backend state");
        backend.request_intra == vec![0]
    });
    service.stop().expect("stop service");
    drop(source_tx);
}

fn assert_send_sync<T: Send + Sync>() {}
fn assert_send<T: Send>() {}

#[test]
fn test_stream_handles_and_service_are_thread_safe() {
    assert_send_sync::<VencStream>();
    assert_send_sync::<VencService>();
}

#[test]
fn test_real_worker_payloads_are_send() {
    assert_send::<ViSource>();
    assert_send::<HantroBackend>();
    assert_send::<SourceFrame>();
}
#[test]
fn test_capture_error_reaches_streams_and_stop() {
    let (source_tx, source_rx) = mpsc::channel();
    let source_state = Arc::new(Mutex::new(FakeSourceState::default()));
    source_state.lock().expect("source state").fail_capture = true;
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
        TEST_MAIN,
        TEST_SUB,
    )
    .expect("start service");
    for stream in &streams {
        assert!(matches!(
            stream.recv_timeout(Duration::from_secs(1)),
            Err(VencError::WorkerFailed(_))
        ));
    }
    assert!(matches!(
        service.stop(),
        Err(VencError::WorkerFailed(message)) if message == "capture failed in test"
    ));
    drop(source_tx);
}

#[test]
fn test_worker_panic_marks_service_fatal() {
    let (source_tx, source_rx) = mpsc::channel();
    let source_state = Arc::new(Mutex::new(FakeSourceState::default()));
    let source = FakeSource {
        state: Arc::clone(&source_state),
        frames: source_rx,
    };
    let backend_state = Arc::new(Mutex::new(FakeBackendState::default()));
    backend_state.lock().expect("backend state").panic_encode = true;
    let backend = FakeBackend::new(Arc::clone(&backend_state));
    let (mut service, streams) = VencService::start_with_parts(
        Box::new(source),
        Box::new(backend),
        vec![spec(VideoChannel::Main, 16, 8)],
        TEST_MAIN,
        TEST_SUB,
    )
    .expect("start service");
    source_tx
        .send(frame(0x1000, 192, 0x2000, 96, 1, 1, None))
        .expect("send frame");
    assert!(matches!(
        streams[0].recv_timeout(Duration::from_secs(1)),
        Err(VencError::WorkerFailed(message)) if message.contains("panicked")
    ));
    assert!(matches!(
        service.stop(),
        Err(VencError::WorkerPanicked { role: "encode" })
    ));
    drop(source_tx);
}

#[test]
fn test_capture_panic_marks_service_fatal() {
    let (source_tx, source_rx) = mpsc::channel();
    let source_state = Arc::new(Mutex::new(FakeSourceState::default()));
    source_state.lock().expect("source state").panic_capture = true;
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
        TEST_MAIN,
        TEST_SUB,
    )
    .expect("start service");
    assert!(matches!(
        streams[0].recv_timeout(Duration::from_secs(1)),
        Err(VencError::WorkerFailed(message)) if message.contains("panicked")
    ));
    assert!(matches!(
        service.stop(),
        Err(VencError::WorkerPanicked { role: "capture" })
    ));
    drop(source_tx);
}

#[test]
fn test_buffer_full_retries_same_frame_until_it_fits() {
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
        TEST_MAIN,
        TEST_SUB,
    )
    .expect("start service");
    backend_state
        .lock()
        .expect("backend state")
        .buffer_full_remaining = 1;
    source_tx
        .send(frame(0x1000, 192, 0x2000, 96, 7, 7, None))
        .expect("send frame");
    let frame = streams[0]
        .recv_timeout(Duration::from_secs(1))
        .expect("retried frame");
    assert_eq!(frame.sequence(), 7);
    let backend = backend_state.lock().expect("backend state");
    assert_eq!(backend.encodes.len(), 2);
    assert_eq!(backend.encodes[0], backend.encodes[1]);
    drop(backend);
    service.stop().expect("stop service");
    drop(source_tx);
}

#[test]
fn test_buffer_full_retry_limit_drops_frame_and_continues() {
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
        TEST_MAIN,
        TEST_SUB,
    )
    .expect("start service");
    backend_state
        .lock()
        .expect("backend state")
        .buffer_full_remaining = 10;
    source_tx
        .send(frame(0x1000, 192, 0x2000, 96, 8, 8, None))
        .expect("send frame");
    wait_until(|| streams[0].dropped_frames() == 1);
    assert_eq!(
        backend_state.lock().expect("backend state").encodes.len(),
        MAX_ENCODE_ATTEMPTS
    );
    backend_state
        .lock()
        .expect("backend state")
        .buffer_full_remaining = 0;
    source_tx
        .send(frame(0x1000, 192, 0x2000, 96, 9, 9, None))
        .expect("send recovery frame");
    let frame = streams[0]
        .recv_timeout(Duration::from_secs(1))
        .expect("service continues after dropped picture");
    assert_eq!(frame.sequence(), 9);
    service.stop().expect("stop service");
    drop(source_tx);
}

#[test]
fn test_controls_and_recv_after_stop_return_stream_closed() {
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
        TEST_MAIN,
        TEST_SUB,
    )
    .expect("start service");
    service.stop().expect("stop service");
    assert!(matches!(
        streams[0].request_intra(),
        Err(VencError::StreamClosed)
    ));
    assert!(matches!(
        streams[0].reconfigure(RcConfig::default()),
        Err(VencError::StreamClosed)
    ));
    assert!(matches!(
        streams[0].try_recv(),
        Err(VencError::StreamClosed)
    ));
    assert!(matches!(
        streams[0].recv_timeout(Duration::from_millis(10)),
        Err(VencError::StreamClosed)
    ));
    drop(source_tx);
}
#[test]
fn test_validate_spec_geometry_rejects_channel_mismatch() {
    let main = Resolution {
        width: 16,
        height: 8,
    };
    let sub = Resolution {
        width: 8,
        height: 8,
    };
    assert!(validate_spec_geometry(&[spec(VideoChannel::Main, 16, 8)], main, sub).is_ok());
    assert!(validate_spec_geometry(&[spec(VideoChannel::Sub, 8, 8)], main, sub).is_ok());
    assert!(matches!(
        validate_spec_geometry(&[spec(VideoChannel::Main, 8, 16)], main, sub),
        Err(VencError::ChannelMismatch {
            channel: VideoChannel::Main,
            spec_width: 8,
            spec_height: 16,
            spec_stride: 8,
            channel_width: 16,
            channel_height: 8,
        })
    ));
    let mut stride_spec = spec(VideoChannel::Main, 16, 8);
    stride_spec.video.input_row_length = 32;
    assert!(matches!(
        validate_spec_geometry(&[stride_spec], main, sub),
        Err(VencError::ChannelMismatch {
            channel: VideoChannel::Main,
            spec_width: 16,
            spec_height: 8,
            spec_stride: 32,
            channel_width: 16,
            channel_height: 8,
        })
    ));
    assert!(matches!(
        validate_spec_geometry(&[spec(VideoChannel::Main, 65_536, 65_536)], main, sub),
        Err(VencError::Backend(HantroError::Encode(
            EncoderError::InvalidConfig
        )))
    ));
}

#[test]
fn test_output_buffer_bytes_matches_probe_formula() {
    assert_eq!(output_buffer_bytes(&EncoderConfig::default()), 460_800);
    assert_eq!(
        output_buffer_bytes(&EncoderConfig {
            width: 16,
            height: 8,
            ..EncoderConfig::default()
        }),
        128 * 1024
    );
}

#[test]
fn test_full_output_does_not_stall_other_stream_or_controls() {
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
        TEST_MAIN,
        TEST_SUB,
    )
    .expect("start service");
    for sequence in 1..=4 {
        source_tx
            .send(frame(0x1000, 192, 0x2000, 96, sequence, sequence, None))
            .expect("send fill frame");
        wait_until(|| {
            let state = streams[0].shared.state.lock().expect("service state");
            state.streams[0].output.len() == sequence as usize
                && state.streams[1].output.len() == sequence as usize
        });
    }
    for expected in 1..=4 {
        let frame = streams[1]
            .recv_timeout(Duration::from_secs(1))
            .expect("sub initial frame");
        assert_eq!(frame.sequence(), expected);
    }
    let rc = RcConfig {
        gop_len: 17,
        ..RcConfig::default()
    };
    streams[0]
        .reconfigure(rc)
        .expect("reconfigure while main output is full");
    for sequence in 5..=8 {
        source_tx
            .send(frame(0x1000, 192, 0x2000, 96, sequence, sequence, None))
            .expect("send frame while main is full");
        let frame = streams[1]
            .recv_timeout(Duration::from_secs(1))
            .expect("sub continues while main output is full");
        assert_eq!(frame.sequence(), sequence);
    }
    wait_until(|| streams[0].dropped_frames() > 0);
    {
        let state = streams[0].shared.state.lock().expect("service state");
        assert_eq!(state.streams[0].output.len(), OUTPUT_QUEUE_CAPACITY);
        assert_eq!(state.streams[1].output.len(), 0);
    }
    {
        let backend = backend_state.lock().expect("backend state");
        assert!(backend.reconfigure.contains(&(0, rc)));
        assert_eq!(
            backend
                .encodes
                .iter()
                .filter(|(session, _, _)| *session == 0)
                .count(),
            OUTPUT_QUEUE_CAPACITY
        );
    }
    service.stop().expect("stop service");
    drop(source_tx);
}

#[test]
fn test_reconfigure_timeout_returns_timeout_and_worker_stays_alive() {
    let (source_tx, source_rx) = mpsc::channel();
    let source_state = Arc::new(Mutex::new(FakeSourceState::default()));
    let source = FakeSource {
        state: Arc::clone(&source_state),
        frames: source_rx,
    };
    let (entered_tx, entered_rx) = mpsc::sync_channel(1);
    let (release_tx, release_rx) = mpsc::channel();
    let backend_state = Arc::new(Mutex::new(FakeBackendState::default()));
    let backend = FakeBackend {
        state: Arc::clone(&backend_state),
        gate: None,
        reconfigure_gate: Some(EncodeGate {
            entered: entered_tx,
            release: release_rx,
        }),
        create_gate: None,
        block_create_at: None,
        create_calls: 0,
    };
    let (mut service, streams) = VencService::start_with_parts(
        Box::new(source),
        Box::new(backend),
        vec![spec(VideoChannel::Main, 16, 8)],
        TEST_MAIN,
        TEST_SUB,
    )
    .expect("start service");
    let timeout = Duration::from_millis(20);
    let result = streams[0].reconfigure_timeout(RcConfig::default(), timeout);
    assert!(matches!(result, Err(VencError::Timeout(value)) if value == timeout));
    assert_eq!(
        entered_rx
            .recv_timeout(Duration::from_secs(1))
            .expect("reconfigure entered"),
        0
    );
    release_tx.send(0).expect("release reconfigure");
    source_tx
        .send(frame(0x1000, 192, 0x2000, 96, 1, 1, None))
        .expect("send frame");
    let frame = streams[0]
        .recv_timeout(Duration::from_secs(1))
        .expect("frame after reconfigure timeout");
    assert_eq!(frame.sequence(), 1);
    service.stop().expect("stop service");
    drop(source_tx);
}

#[test]
fn test_fatal_error_leaves_already_encoded_frames_drainable() {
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
        TEST_MAIN,
        TEST_SUB,
    )
    .expect("start service");
    source_tx
        .send(frame(0x1000, 192, 0x2000, 96, 1, 1, None))
        .expect("send queued frame");
    wait_until(|| {
        let state = streams[0].shared.state.lock().expect("service state");
        state.streams[0].output.len() == 1
    });
    backend_state.lock().expect("backend state").fail_encode = true;
    source_tx
        .send(frame(0x1000, 192, 0x2000, 96, 2, 2, None))
        .expect("send failing frame");
    wait_until(|| {
        let state = streams[0].shared.state.lock().expect("service state");
        state.fatal.is_some()
    });
    let frame = streams[0]
        .recv_timeout(Duration::from_secs(1))
        .expect("queued output remains drainable after fatal");
    assert_eq!(frame.sequence(), 1);
    assert!(matches!(
        streams[0].recv_timeout(Duration::from_secs(1)),
        Err(VencError::WorkerFailed(_))
    ));
    assert!(matches!(
        service.stop(),
        Err(VencError::Backend(HantroError::UnexpectedAsicId(0)))
    ));
    assert!(matches!(
        streams[0].recv_timeout(Duration::from_millis(10)),
        Err(VencError::StreamClosed)
    ));
    drop(source_tx);
}
#[test]
fn test_filling_output_queue_clears_queued_input_and_counts_drops() {
    let (source_tx, source_rx) = mpsc::channel();
    let source_state = Arc::new(Mutex::new(FakeSourceState::default()));
    let source = FakeSource {
        state: Arc::clone(&source_state),
        frames: source_rx,
    };
    let (entered_tx, entered_rx) = mpsc::sync_channel(4);
    let (release_tx, release_rx) = mpsc::channel();
    let backend_state = Arc::new(Mutex::new(FakeBackendState::default()));
    let backend = FakeBackend {
        state: Arc::clone(&backend_state),
        gate: Some(EncodeGate {
            entered: entered_tx,
            release: release_rx,
        }),
        reconfigure_gate: None,
        create_gate: None,
        block_create_at: None,
        create_calls: 0,
    };
    let (mut service, streams) = VencService::start_with_parts(
        Box::new(source),
        Box::new(backend),
        vec![spec(VideoChannel::Main, 16, 8)],
        TEST_MAIN,
        TEST_SUB,
    )
    .expect("start service");
    for sequence in 1..=3 {
        source_tx
            .send(frame(0x1000, 192, 0x2000, 96, sequence, sequence, None))
            .expect("send fill frame");
        assert_eq!(
            entered_rx
                .recv_timeout(Duration::from_secs(1))
                .expect("encode entered"),
            0
        );
        release_tx.send(0).expect("release fill frame");
        wait_until(|| {
            let state = streams[0].shared.state.lock().expect("service state");
            state.streams[0].output.len() == sequence as usize
        });
    }
    source_tx
        .send(frame(0x1000, 192, 0x2000, 96, 4, 4, None))
        .expect("send filling frame");
    assert_eq!(
        entered_rx
            .recv_timeout(Duration::from_secs(1))
            .expect("filling encode entered"),
        0
    );
    for sequence in 5..=6 {
        source_tx
            .send(frame(0x1000, 192, 0x2000, 96, sequence, sequence, None))
            .expect("send queued frame");
    }
    wait_until(|| {
        let state = streams[0].shared.state.lock().expect("service state");
        state.streams[0].input.len() == INPUT_QUEUE_CAPACITY
    });
    release_tx.send(0).expect("release filling frame");
    wait_until(|| {
        let state = streams[0].shared.state.lock().expect("service state");
        state.streams[0].output.len() == OUTPUT_QUEUE_CAPACITY
            && state.streams[0].input.is_empty()
            && state.streams[0].dropped_frames == 2
    });
    assert_eq!(
        backend_state.lock().expect("backend state").encodes.len(),
        OUTPUT_QUEUE_CAPACITY
    );
    service.stop().expect("stop service");
    drop(source_tx);
}

#[test]
fn test_full_output_releases_leases_so_three_streams_continue_with_four_slots() {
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
            spec(VideoChannel::Main, 16, 8),
        ],
        TEST_MAIN,
        TEST_SUB,
    )
    .expect("start service");
    let live = Arc::new(AtomicUsize::new(0));
    for sequence in 1..=OUTPUT_QUEUE_CAPACITY as u64 {
        wait_until(|| live.load(Ordering::SeqCst) < 4);
        source_tx
            .send(tracked_frame(&live, sequence))
            .expect("send initial frame");
        let frame = streams[2]
            .recv_timeout(Duration::from_secs(1))
            .expect("healthy stream initial frame");
        assert_eq!(frame.sequence(), sequence);
        wait_until(|| {
            let state = streams[0].shared.state.lock().expect("service state");
            state.streams[0].output.len() == sequence as usize
                && state.streams[1].output.len() == sequence as usize
        });
    }
    for sequence in (OUTPUT_QUEUE_CAPACITY as u64 + 1)..=(OUTPUT_QUEUE_CAPACITY as u64 + 4) {
        wait_until(|| live.load(Ordering::SeqCst) < 4);
        source_tx
            .send(tracked_frame(&live, sequence))
            .expect("send frame with stalled streams");
        let frame = streams[2]
            .recv_timeout(Duration::from_secs(1))
            .expect("healthy stream continues with stalled consumers");
        assert_eq!(frame.sequence(), sequence);
    }
    wait_until(|| {
        let state = streams[0].shared.state.lock().expect("service state");
        state.streams[0].dropped_frames == 4 && state.streams[1].dropped_frames == 4
    });
    {
        let state = streams[0].shared.state.lock().expect("service state");
        for stalled in [0, 1] {
            assert_eq!(state.streams[stalled].output.len(), OUTPUT_QUEUE_CAPACITY);
            assert!(state.streams[stalled].input.is_empty());
        }
    }
    assert_eq!(
        backend_state
            .lock()
            .expect("backend state")
            .encodes
            .iter()
            .filter(|(session, _, _)| *session != 2)
            .count(),
        OUTPUT_QUEUE_CAPACITY * 2
    );
    service.stop().expect("stop service");
    drop(source_tx);
    wait_until(|| live.load(Ordering::SeqCst) == 0);
}
#[test]
fn test_streams_stalling_at_different_times_release_leases_and_keep_healthy_stream() {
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
            spec(VideoChannel::Main, 16, 8),
        ],
        TEST_MAIN,
        TEST_SUB,
    )
    .expect("start service");
    let live = Arc::new(AtomicUsize::new(0));
    let capacity = OUTPUT_QUEUE_CAPACITY as u64;
    for sequence in 1..=capacity {
        wait_until(|| live.load(Ordering::SeqCst) < 4);
        source_tx
            .send(tracked_frame(&live, sequence))
            .expect("send frame while only first stream stalls");
        for healthy in [1, 2] {
            let frame = streams[healthy]
                .recv_timeout(Duration::from_secs(1))
                .expect("healthy stream frame");
            assert_eq!(frame.sequence(), sequence);
        }
        wait_until(|| {
            let state = streams[0].shared.state.lock().expect("service state");
            state.streams[0].output.len() == sequence as usize
        });
    }
    for sequence in (capacity + 1)..=(capacity * 2) {
        wait_until(|| live.load(Ordering::SeqCst) < 4);
        source_tx
            .send(tracked_frame(&live, sequence))
            .expect("send frame while second stream stalls");
        let frame = streams[2]
            .recv_timeout(Duration::from_secs(1))
            .expect("third stream continues while second fills");
        assert_eq!(frame.sequence(), sequence);
        wait_until(|| {
            let state = streams[0].shared.state.lock().expect("service state");
            state.streams[1].output.len() == (sequence - capacity) as usize
        });
    }
    for sequence in (capacity * 2 + 1)..=(capacity * 2 + 4) {
        wait_until(|| live.load(Ordering::SeqCst) < 4);
        source_tx
            .send(tracked_frame(&live, sequence))
            .expect("send frame with both streams stalled");
        let frame = streams[2]
            .recv_timeout(Duration::from_secs(1))
            .expect("third stream continues with both consumers stalled");
        assert_eq!(frame.sequence(), sequence);
    }
    wait_until(|| {
        let state = streams[0].shared.state.lock().expect("service state");
        state.streams[0].dropped_frames == capacity * 2
            && state.streams[1].dropped_frames == capacity
    });
    {
        let state = streams[0].shared.state.lock().expect("service state");
        for stalled in [0, 1] {
            assert_eq!(state.streams[stalled].output.len(), OUTPUT_QUEUE_CAPACITY);
            assert!(state.streams[stalled].input.is_empty());
        }
    }
    {
        let backend = backend_state.lock().expect("backend state");
        assert_eq!(
            backend
                .encodes
                .iter()
                .filter(|(session, _, _)| *session == 0)
                .count(),
            OUTPUT_QUEUE_CAPACITY
        );
        assert_eq!(
            backend
                .encodes
                .iter()
                .filter(|(session, _, _)| *session == 1)
                .count(),
            OUTPUT_QUEUE_CAPACITY * 2
        );
        assert_eq!(
            backend
                .encodes
                .iter()
                .filter(|(session, _, _)| *session == 2)
                .count(),
            OUTPUT_QUEUE_CAPACITY * 3
        );
    }
    service.stop().expect("stop service");
    drop(source_tx);
    wait_until(|| live.load(Ordering::SeqCst) == 0);
}

#[test]
fn test_shared_start_never_toggles_capture() {
    let (source_tx, source_rx) = mpsc::channel();
    let source_state = Arc::new(Mutex::new(FakeSourceState::default()));
    let source = FakeSource {
        state: Arc::clone(&source_state),
        frames: source_rx,
    };
    let backend_state = Arc::new(Mutex::new(FakeBackendState::default()));
    let backend = FakeBackend::new(Arc::clone(&backend_state));
    let (mut service, streams) = VencService::start_shared_with_parts(
        Box::new(source),
        Box::new(backend),
        vec![spec(VideoChannel::Main, 16, 8)],
        TEST_MAIN,
        TEST_SUB,
    )
    .expect("start shared service");
    assert_eq!(source_state.lock().expect("source state").starts, 0);
    source_tx
        .send(frame(0x1000, 192, 0x2000, 96, 1, 1, None))
        .expect("send frame");
    let frame = streams[0]
        .recv_timeout(Duration::from_secs(1))
        .expect("shared stream encodes");
    assert_eq!(frame.sequence(), 1);
    service.stop().expect("stop service");
    assert_eq!(source_state.lock().expect("source state").stops, 0);
    drop(source_tx);
}

#[test]
fn test_add_encoder_appends_stream_and_encodes() {
    let (source_tx, source_rx) = mpsc::channel();
    let source_state = Arc::new(Mutex::new(FakeSourceState::default()));
    let source = FakeSource {
        state: Arc::clone(&source_state),
        frames: source_rx,
    };
    let backend_state = Arc::new(Mutex::new(FakeBackendState::default()));
    let backend = FakeBackend::new(Arc::clone(&backend_state));
    let (mut service, mut streams) = VencService::start_with_parts(
        Box::new(source),
        Box::new(backend),
        vec![spec(VideoChannel::Main, 16, 8)],
        TEST_MAIN,
        TEST_SUB,
    )
    .expect("start service");
    let added = service
        .add_encoder(spec(VideoChannel::Sub, 8, 8))
        .expect("add sub encoder");
    assert_eq!(added.id().index(), 1);
    streams.push(added);
    source_tx
        .send(frame(0x1000, 192, 0x2000, 96, 1, 1, None))
        .expect("send frame");
    let main_frame = streams[0]
        .recv_timeout(Duration::from_secs(1))
        .expect("main stream frame");
    assert_eq!(main_frame.sequence(), 1);
    let sub_frame = streams[1]
        .recv_timeout(Duration::from_secs(1))
        .expect("added stream frame");
    assert_eq!(sub_frame.sequence(), 1);
    assert_eq!(
        backend_state.lock().expect("backend state").input_sizes,
        vec![192, 96]
    );
    assert!(
        backend_state
            .lock()
            .expect("backend state")
            .encodes
            .iter()
            .any(|(session, _, _)| *session == 1)
    );
    service.stop().expect("stop service");
    drop(source_tx);
}

#[test]
fn test_add_encoder_timeout_keeps_session_slots_aligned() {
    let (source_tx, source_rx) = mpsc::channel();
    let source_state = Arc::new(Mutex::new(FakeSourceState::default()));
    let source = FakeSource {
        state: Arc::clone(&source_state),
        frames: source_rx,
    };
    let backend_state = Arc::new(Mutex::new(FakeBackendState::default()));
    let (entered_tx, entered_rx) = mpsc::sync_channel(1);
    let (release_tx, release_rx) = mpsc::sync_channel(1);
    let mut backend = FakeBackend::new(Arc::clone(&backend_state));
    backend.create_gate = Some(EncodeGate {
        entered: entered_tx,
        release: release_rx,
    });
    backend.block_create_at = Some(2);
    let (mut service, mut streams) = VencService::start_with_parts(
        Box::new(source),
        Box::new(backend),
        vec![spec(VideoChannel::Main, 16, 8)],
        TEST_MAIN,
        TEST_SUB,
    )
    .expect("start service");
    let (add_tx, add_rx) = mpsc::channel();
    std::thread::scope(|scope| {
        let add_service = &mut service;
        let add_thread = scope.spawn(move || {
            let result = add_service.add_encoder(spec(VideoChannel::Sub, 8, 8));
            let _ = add_tx.send(matches!(result, Err(VencError::Timeout(_))));
        });
        entered_rx
            .recv_timeout(Duration::from_secs(1))
            .expect("blocked create entered");
        let timed_out = match add_rx.recv_timeout(Duration::from_secs(4)) {
            Ok(timed_out) => timed_out,
            Err(error) => {
                let _ = release_tx.send(0);
                add_thread.join().expect("add thread join");
                panic!("add_encoder did not return while create was blocked: {error}");
            }
        };
        assert!(
            timed_out,
            "add_encoder must time out while create is blocked"
        );
        release_tx.send(0).expect("release blocked create");
        add_thread.join().expect("add thread join");
    });
    let added = service
        .add_encoder(spec(VideoChannel::Sub, 8, 8))
        .expect("second add after timeout");
    assert_eq!(added.id().index(), 1);
    streams.push(added);
    source_tx
        .send(frame(0x1000, 192, 0x2000, 96, 1, 1, None))
        .expect("send frame");
    let main_frame = streams[0]
        .recv_timeout(Duration::from_secs(2))
        .expect("main stream frame");
    let added_frame = streams[1]
        .recv_timeout(Duration::from_secs(2))
        .expect("added stream frame");
    assert_eq!(main_frame.sequence(), 1);
    assert_eq!(added_frame.sequence(), 1);
    assert!(
        backend_state
            .lock()
            .expect("backend state")
            .encodes
            .iter()
            .any(|(session, _, _)| *session == 1)
    );
    service.stop().expect("stop service");
    drop(source_tx);
}

#[test]
fn test_add_encoder_rejects_geometry_mismatch() {
    let (source_tx, source_rx) = mpsc::channel();
    let source_state = Arc::new(Mutex::new(FakeSourceState::default()));
    let source = FakeSource {
        state: Arc::clone(&source_state),
        frames: source_rx,
    };
    let backend_state = Arc::new(Mutex::new(FakeBackendState::default()));
    let backend = FakeBackend::new(Arc::clone(&backend_state));
    let (mut service, _streams) = VencService::start_with_parts(
        Box::new(source),
        Box::new(backend),
        vec![spec(VideoChannel::Main, 16, 8)],
        TEST_MAIN,
        TEST_SUB,
    )
    .expect("start service");
    let result = service.add_encoder(spec(VideoChannel::Main, 32, 8));
    assert!(matches!(result, Err(VencError::ChannelMismatch { .. })));
    assert_eq!(
        backend_state.lock().expect("backend state").input_sizes,
        vec![192]
    );
    service.stop().expect("stop service");
    drop(source_tx);
}

#[test]
fn test_remove_encoder_closes_handles_and_frees_session() {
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
        TEST_MAIN,
        TEST_SUB,
    )
    .expect("start service");
    service
        .remove_encoder(streams[0].id())
        .expect("remove main encoder");
    assert_eq!(
        backend_state.lock().expect("backend state").destroyed,
        vec![0]
    );
    assert!(matches!(
        streams[0].recv_timeout(Duration::from_millis(10)),
        Err(VencError::StreamClosed)
    ));
    assert!(matches!(
        streams[0].try_recv(),
        Err(VencError::StreamClosed)
    ));
    assert!(matches!(
        streams[0].request_intra(),
        Err(VencError::StreamClosed)
    ));
    assert!(matches!(
        streams[0].reconfigure(RcConfig::default()),
        Err(VencError::StreamClosed)
    ));
    assert_eq!(streams[0].dropped_frames(), 0);
    source_tx
        .send(frame(0x1000, 192, 0x2000, 96, 1, 1, None))
        .expect("send frame");
    let frame = streams[1]
        .recv_timeout(Duration::from_secs(1))
        .expect("remaining stream keeps encoding");
    assert_eq!(frame.sequence(), 1);
    assert!(matches!(
        service.remove_encoder(streams[0].id()),
        Err(VencError::UnknownEncoder(_))
    ));
    service.stop().expect("stop service");
    drop(source_tx);
}

#[test]
fn test_removed_stream_position_is_not_reused() {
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
        TEST_MAIN,
        TEST_SUB,
    )
    .expect("start service");
    service
        .remove_encoder(streams[0].id())
        .expect("remove encoder");
    let added = service
        .add_encoder(spec(VideoChannel::Main, 16, 8))
        .expect("add encoder after removal");
    assert_eq!(added.id().index(), 1);
    assert!(matches!(
        streams[0].recv_timeout(Duration::from_millis(10)),
        Err(VencError::StreamClosed)
    ));
    service.stop().expect("stop service");
    drop(source_tx);
}

#[test]
fn test_add_encoder_rejected_after_stop() {
    let (source_tx, source_rx) = mpsc::channel();
    let source_state = Arc::new(Mutex::new(FakeSourceState::default()));
    let source = FakeSource {
        state: Arc::clone(&source_state),
        frames: source_rx,
    };
    let backend_state = Arc::new(Mutex::new(FakeBackendState::default()));
    let backend = FakeBackend::new(Arc::clone(&backend_state));
    let (mut service, _streams) = VencService::start_with_parts(
        Box::new(source),
        Box::new(backend),
        vec![spec(VideoChannel::Main, 16, 8)],
        TEST_MAIN,
        TEST_SUB,
    )
    .expect("start service");
    service.stop().expect("stop service");
    let result = service.add_encoder(spec(VideoChannel::Main, 16, 8));
    assert!(matches!(result, Err(VencError::StreamClosed)));
    drop(source_tx);
}

#[test]
fn test_detach_returns_without_joining_workers() {
    let (source_tx, source_rx) = mpsc::channel();
    let source_state = Arc::new(Mutex::new(FakeSourceState::default()));
    let source = FakeSource {
        state: Arc::clone(&source_state),
        frames: source_rx,
    };
    let (entered_tx, entered_rx) = mpsc::sync_channel(1);
    let (release_tx, release_rx) = mpsc::channel();
    let backend_state = Arc::new(Mutex::new(FakeBackendState::default()));
    let backend = FakeBackend {
        state: Arc::clone(&backend_state),
        gate: Some(EncodeGate {
            entered: entered_tx,
            release: release_rx,
        }),
        reconfigure_gate: None,
        create_gate: None,
        block_create_at: None,
        create_calls: 0,
    };
    let (service, streams) = VencService::start_with_parts(
        Box::new(source),
        Box::new(backend),
        vec![spec(VideoChannel::Main, 16, 8)],
        TEST_MAIN,
        TEST_SUB,
    )
    .expect("start service");
    source_tx
        .send(frame(0x1000, 192, 0x2000, 96, 1, 1, None))
        .expect("send frame");
    assert_eq!(
        entered_rx
            .recv_timeout(Duration::from_secs(1))
            .expect("encode entered"),
        0
    );
    // The encode worker is blocked inside encode_frame; detach must not
    // wait for it to finish.
    let started = Instant::now();
    service.detach();
    assert!(
        started.elapsed() < Duration::from_millis(250),
        "detach blocked on workers"
    );
    release_tx.send(0).expect("release encode");
    assert!(matches!(
        streams[0].recv_timeout(Duration::from_secs(2)),
        Err(VencError::StreamClosed)
    ));
    drop(source_tx);
}

#[test]
fn test_remove_encoder_rejected_after_stop() {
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
        TEST_MAIN,
        TEST_SUB,
    )
    .expect("start service");
    service.stop().expect("stop service");
    let result = service.remove_encoder(streams[0].id());
    assert!(matches!(result, Err(VencError::StreamClosed)));
    assert!(
        backend_state
            .lock()
            .expect("backend state")
            .destroyed
            .is_empty()
    );
    drop(source_tx);
}
