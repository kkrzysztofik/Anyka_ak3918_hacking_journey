// SPDX-License-Identifier: GPL-3.0-or-later
//! Capture/encode service connecting VI frames to Hantro H.264 sessions.

#[cfg(test)]
use std::any::Any;
use std::collections::VecDeque;
use std::io;
use std::sync::mpsc;
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use thiserror::Error;

use crate::h264::job::{EncoderConfig, EncoderError, validate_video};
use crate::h264::rc::RcConfig;
use crate::h264::registers::H8290Status;
use crate::sys::ion::{IonBuffer, IonPool};
use crate::sys::thread::spawn_worker;
use crate::vi::{Resolution, Vi, ViError, ViFrame};

use super::hantro::{HantroDevice, HantroError, HantroInput, HantroSession};

const INPUT_QUEUE_CAPACITY: usize = 2;
const OUTPUT_QUEUE_CAPACITY: usize = 4;
const CAPTURE_POLL_TIMEOUT: Duration = Duration::from_millis(50);
const ENCODE_TIMEOUT: Duration = Duration::from_secs(1);
const CONTROL_TIMEOUT: Duration = Duration::from_secs(2);
const MAX_ENCODE_ATTEMPTS: usize = 4;

/// Identifies one registered encoder stream within a [`VencService`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct EncoderId(usize);

impl EncoderId {
    /// Zero-based position of the encoder in its service's stream table.
    ///
    /// `start` and `start_shared` hand out positions in `specs` order, and
    /// `add_encoder` hands out the next free position. Positions of removed
    /// streams stay reserved and are never reused.
    pub fn index(self) -> usize {
        self.0
    }
}

/// Which slice of a captured [`ViFrame`] an encoder consumes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VideoChannel {
    /// Main channel (sensor-native geometry).
    Main,
    /// Sub channel (640x360 on the bench camera).
    Sub,
}

/// Configuration for one encoder stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EncoderSpec {
    /// Channel whose frame slice this encoder consumes.
    pub channel: VideoChannel,
    /// Static H.264 geometry and header settings.
    pub video: EncoderConfig,
    /// Initial rate-control and GOP settings.
    pub rc: RcConfig,
}

/// One owned Annex B picture produced by the encoder service.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EncodedFrame {
    data: Vec<u8>,
    timestamp_ms: u64,
    sequence: u64,
    intra: bool,
    channel: VideoChannel,
}

impl EncodedFrame {
    /// Borrow the Annex B picture bytes.
    pub fn data(&self) -> &[u8] {
        &self.data
    }

    /// Consume the frame and return its owned Annex B bytes.
    pub fn into_data(self) -> Vec<u8> {
        self.data
    }

    /// Capture timestamp in milliseconds, copied from the source VI frame.
    pub fn timestamp_ms(&self) -> u64 {
        self.timestamp_ms
    }

    /// Source VI sequence number, copied from the source VI frame.
    pub fn sequence(&self) -> u64 {
        self.sequence
    }

    /// Whether the picture is an IDR/intra picture.
    pub fn is_intra(&self) -> bool {
        self.intra
    }

    /// Channel that supplied the input frame.
    pub fn channel(&self) -> VideoChannel {
        self.channel
    }
}

/// Errors from starting, stopping, or consuming the VENC service.
#[derive(Debug, Error)]
pub enum VencError {
    /// VI capture failed.
    #[error("VI capture failed: {0}")]
    Capture(#[from] ViError),
    /// Hantro backend or encoder-session operation failed.
    #[error("Hantro backend failed: {0}")]
    Backend(#[from] HantroError),
    /// ION allocation failed.
    #[error("ION allocation failed: {0}")]
    Ion(#[from] crate::sys::ion::IonError),
    /// The encoder reported more output bytes than the output buffer holds.
    #[error("encoder produced {bytes} bytes into a {capacity}-byte output buffer")]
    OutputTooLarge {
        /// Reported byte count.
        bytes: usize,
        /// Output buffer capacity.
        capacity: usize,
    },
    /// A worker thread could not be spawned.
    #[error("failed to spawn {role} worker: {source}")]
    Spawn {
        /// Worker role (capture or encode).
        role: &'static str,
        /// OS thread creation error.
        #[source]
        source: io::Error,
    },
    /// The service requires at least one encoder.
    #[error("at least one encoder is required")]
    NoEncoders,
    /// An encoder id is not registered in this service.
    #[error("encoder {0:?} does not exist")]
    UnknownEncoder(EncoderId),
    /// An encoder spec does not match the configured VI channel geometry.
    #[error(
        "encoder for {channel:?} uses width {spec_width}, height {spec_height}, stride {spec_stride}; VI channel is {channel_width}x{channel_height}"
    )]
    ChannelMismatch {
        /// Channel configured by the encoder spec.
        channel: VideoChannel,
        /// Coded width requested by the encoder spec.
        spec_width: u32,
        /// Coded height requested by the encoder spec.
        spec_height: u32,
        /// Effective input stride requested by the encoder spec.
        spec_stride: u32,
        /// Normalized width of the selected VI channel.
        channel_width: u32,
        /// Normalized height of the selected VI channel.
        channel_height: u32,
    },
    /// The selected frame slice length does not match the encoder session.
    #[error("frame for {channel:?} has {actual} bytes; encoder needs {expected}")]
    InvalidFrame {
        /// Channel being encoded.
        channel: VideoChannel,
        /// Input bytes required by the encoder session.
        expected: usize,
        /// Input bytes available in the frame slice.
        actual: usize,
    },
    /// The selected frame slice has no valid physical address.
    #[error("frame for {channel:?} has no physical address")]
    MissingFrameAddress {
        /// Channel being encoded.
        channel: VideoChannel,
    },
    /// The service is stopped or the stream is otherwise closed.
    #[error("encoder stream is closed")]
    StreamClosed,
    /// No output frame arrived before the caller's deadline.
    #[error("encoder stream timed out after {0:?}")]
    Timeout(Duration),
    /// A worker failed and stopped the service.
    #[error("encoder worker failed: {0}")]
    WorkerFailed(String),
    /// A worker thread panicked.
    #[error("{role} worker panicked")]
    WorkerPanicked {
        /// Worker role (capture or encode).
        role: &'static str,
    },
    /// The service mutex is poisoned.
    #[error("encoder service lock is poisoned")]
    LockPoisoned,
}

/// A captured frame plus the lease guard that keeps its V4L2 slot alive.
#[derive(Clone)]
pub(crate) struct SourceFrame {
    pub(crate) main_phys: Option<u32>,
    pub(crate) sub_phys: Option<u32>,
    pub(crate) main_len: usize,
    pub(crate) sub_len: usize,
    pub(crate) timestamp_ms: u64,
    pub(crate) sequence: u64,
    pub(crate) _guard: Option<ViFrame>,
    #[cfg(test)]
    pub(crate) _test_guard: Option<Arc<dyn Any + Send + Sync>>,
}

impl SourceFrame {
    fn from_vi_frame(frame: ViFrame) -> Self {
        let main_phys = frame.phys_at(0);
        let sub_phys = frame.phys_at(frame.main_len());
        let main_len = frame.main_len();
        let sub_len = frame.sub_len();
        let timestamp_ms = frame.timestamp_ms();
        let sequence = frame.seq();
        Self {
            main_phys,
            sub_phys,
            main_len,
            sub_len,
            timestamp_ms,
            sequence,
            _guard: Some(frame),
            #[cfg(test)]
            _test_guard: None,
        }
    }

    pub(crate) fn slice(&self, channel: VideoChannel) -> (Option<u32>, usize) {
        match channel {
            VideoChannel::Main => (self.main_phys, self.main_len),
            VideoChannel::Sub => (self.sub_phys, self.sub_len),
        }
    }
}

/// Capture source consumed by the capture worker.
///
/// A source dropped after `start` must release its capture hardware; a
/// thread-spawn failure drops the source without a separate `stop` call.
pub(crate) trait FrameSource: Send {
    fn start(&mut self) -> Result<(), VencError>;
    fn next_frame(&mut self, timeout: Duration) -> Result<Option<SourceFrame>, VencError>;
    fn stop(&mut self) -> Result<(), VencError>;
}

/// Encoded bytes and frame type returned by an encoder backend.
pub(crate) struct EncodedPayload {
    pub(crate) data: Vec<u8>,
    pub(crate) intra: bool,
}

/// Hardware encoder backend owned by the encode worker.
pub(crate) trait EncodeBackend: Send {
    /// Create the encoder session at `slot`, growing the session table with
    /// empty holes as needed. The slot is the stream-table index, so an
    /// abandoned add cannot shift later sessions.
    fn create_session(&mut self, slot: usize, spec: &EncoderSpec) -> Result<usize, VencError>;
    fn encode_frame(
        &mut self,
        session: usize,
        input: HantroInput,
        timeout: Duration,
    ) -> Result<EncodedPayload, VencError>;
    fn request_intra(&mut self, session: usize);
    fn reconfigure(&mut self, session: usize, rc: RcConfig) -> Result<(), VencError>;
    /// Release one session and its output buffer. Idempotent for unknown or
    /// already released sessions.
    fn destroy_session(&mut self, session: usize) -> Result<(), VencError>;
}

enum ControlMessage {
    RequestIntra {
        stream: usize,
    },
    Reconfigure {
        stream: usize,
        rc: RcConfig,
        reply: mpsc::SyncSender<Result<(), VencError>>,
    },
    /// Create one encoder session on the encode worker; the reply carries
    /// the session's input size.
    AddEncoder {
        slot: usize,
        spec: EncoderSpec,
        reply: mpsc::SyncSender<Result<usize, VencError>>,
    },
    /// Release one encoder session on the encode worker.
    RemoveEncoder {
        stream: usize,
        reply: mpsc::SyncSender<Result<(), VencError>>,
    },
}

struct StreamState {
    channel: VideoChannel,
    input_bytes: usize,
    input: VecDeque<SourceFrame>,
    output: VecDeque<EncodedFrame>,
    dropped_frames: u64,
    /// Set by `remove_encoder`. The table position is never reused, so old
    /// handles keep resolving to this tombstone and see `StreamClosed`.
    retired: bool,
}

struct ServiceState {
    shutdown: bool,
    fatal: Option<String>,
    streams: Vec<StreamState>,
    controls: VecDeque<ControlMessage>,
    next_stream: usize,
}

struct ServiceShared {
    state: Mutex<ServiceState>,
    cv: Condvar,
}

impl ServiceShared {
    fn new(streams: Vec<StreamState>) -> Self {
        Self {
            state: Mutex::new(ServiceState {
                shutdown: false,
                fatal: None,
                streams,
                controls: VecDeque::new(),
                next_stream: 0,
            }),
            cv: Condvar::new(),
        }
    }

    fn lock(&self) -> Result<MutexGuard<'_, ServiceState>, VencError> {
        self.state.lock().map_err(|_| VencError::LockPoisoned)
    }

    /// Returns true when shutdown was requested or the lock is poisoned.
    fn is_shutdown(&self) -> bool {
        self.state
            .lock()
            .map(|state| state.shutdown)
            .unwrap_or(true)
    }

    fn begin_shutdown(&self, fatal: Option<String>) -> Result<(), VencError> {
        let mut state = self.lock()?;
        if let Some(message) = fatal
            && state.fatal.is_none()
        {
            state.fatal = Some(message);
        }
        state.shutdown = true;
        for stream in &mut state.streams {
            // Output frames are kept so consumers can drain what was already
            // encoded before observing the fatal/shutdown state. `stop` clears
            // them after the workers have joined.
            stream.input.clear();
        }
        let fatal_message = state.fatal.clone();
        while let Some(control) = state.controls.pop_front() {
            let error = match &fatal_message {
                Some(message) => VencError::WorkerFailed(message.clone()),
                None => VencError::StreamClosed,
            };
            match control {
                ControlMessage::RequestIntra { .. } => {}
                ControlMessage::Reconfigure { reply, .. } => {
                    let _ = reply.send(Err(error));
                }
                ControlMessage::AddEncoder { reply, .. } => {
                    let _ = reply.send(Err(error));
                }
                ControlMessage::RemoveEncoder { reply, .. } => {
                    let _ = reply.send(Err(error));
                }
            }
        }
        drop(state);
        self.cv.notify_all();
        Ok(())
    }

    fn fail(&self, error: &VencError) {
        let _ = self.begin_shutdown(Some(error.to_string()));
    }

    /// Offer a frame to every encoder queue.
    ///
    /// A poisoned state lock drops the frame; capture then stops via
    /// [`ServiceShared::is_shutdown`] and the failure is reported through the
    /// worker that observes the poisoned lock.
    fn dispatch(&self, frame: SourceFrame) {
        let Ok(mut state) = self.state.lock() else {
            return;
        };
        if state.shutdown {
            return;
        }
        let mut pushed = false;
        for stream in &mut state.streams {
            if stream.retired {
                continue;
            }
            if stream.output.len() >= OUTPUT_QUEUE_CAPACITY
                || stream.input.len() >= INPUT_QUEUE_CAPACITY
            {
                stream.dropped_frames = stream.dropped_frames.saturating_add(1);
            } else {
                stream.input.push_back(frame.clone());
                pushed = true;
            }
        }
        drop(state);
        if pushed {
            self.cv.notify_all();
        }
    }
}

struct Job {
    stream: usize,
    channel: VideoChannel,
    input_bytes: usize,
    frame: SourceFrame,
}

/// A control request dequeued under the state lock but executed without it.
///
/// Backend operations can block (session creation in particular); holding the
/// state lock across them stalls `add_encoder`'s timeout cleanup and shutdown.
fn process_control(backend: &mut dyn EncodeBackend, control: ControlMessage) {
    match control {
        ControlMessage::RequestIntra { stream } => backend.request_intra(stream),
        ControlMessage::Reconfigure { stream, rc, reply } => {
            let result = backend.reconfigure(stream, rc);
            let _ = reply.send(result);
        }
        ControlMessage::AddEncoder { slot, spec, reply } => {
            let _ = reply.send(backend.create_session(slot, &spec));
        }
        ControlMessage::RemoveEncoder { stream, reply } => {
            let _ = reply.send(backend.destroy_session(stream));
        }
    }
}

enum NextWork {
    Control(ControlMessage),
    Job(Job),
    Shutdown,
}

fn next_work(shared: &ServiceShared) -> Result<NextWork, VencError> {
    let mut state = shared.lock()?;
    loop {
        if state.shutdown {
            return Ok(NextWork::Shutdown);
        }
        if let Some(control) = state.controls.pop_front() {
            return Ok(NextWork::Control(control));
        }
        if let Some(job) = next_job(&mut state) {
            return Ok(NextWork::Job(job));
        }
        state = shared.cv.wait(state).map_err(|_| VencError::LockPoisoned)?;
    }
}

fn next_job(state: &mut ServiceState) -> Option<Job> {
    let count = state.streams.len();
    for offset in 0..count {
        let index = (state.next_stream + offset) % count;
        if state.streams[index].output.len() >= OUTPUT_QUEUE_CAPACITY {
            continue;
        }
        if let Some(frame) = state.streams[index].input.pop_front() {
            let channel = state.streams[index].channel;
            let input_bytes = state.streams[index].input_bytes;
            state.next_stream = (index + 1) % count;
            return Some(Job {
                stream: index,
                channel,
                input_bytes,
                frame,
            });
        }
    }
    None
}

struct CaptureExit {
    source: Box<dyn FrameSource>,
    result: Result<(), VencError>,
}

struct PanicGuard<'a> {
    shared: &'a ServiceShared,
    role: &'static str,
    armed: bool,
}

impl<'a> PanicGuard<'a> {
    fn new(shared: &'a ServiceShared, role: &'static str) -> Self {
        Self {
            shared,
            role,
            armed: true,
        }
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for PanicGuard<'_> {
    fn drop(&mut self) {
        if self.armed {
            self.shared
                .fail(&VencError::WorkerPanicked { role: self.role });
        }
    }
}

fn capture_worker(source: Box<dyn FrameSource>, shared: Arc<ServiceShared>) -> CaptureExit {
    let mut guard = PanicGuard::new(&shared, "capture");
    let exit = capture_worker_inner(source, &shared);
    guard.disarm();
    exit
}

fn capture_worker_inner(mut source: Box<dyn FrameSource>, shared: &ServiceShared) -> CaptureExit {
    let mut result = Ok(());
    loop {
        if shared.is_shutdown() {
            break;
        }
        let poll_started = Instant::now();
        match source.next_frame(CAPTURE_POLL_TIMEOUT) {
            Ok(Some(frame)) => shared.dispatch(frame),
            Ok(None) => {
                // A source may return immediately when capture is inactive;
                // finish the poll interval so the worker does not busy-spin.
                if let Some(remaining) = CAPTURE_POLL_TIMEOUT.checked_sub(poll_started.elapsed()) {
                    std::thread::sleep(remaining);
                }
            }
            Err(error) => {
                shared.fail(&error);
                result = Err(error);
                break;
            }
        }
    }
    CaptureExit { source, result }
}

fn encode_worker(
    mut backend: Box<dyn EncodeBackend>,
    shared: Arc<ServiceShared>,
) -> Result<(), VencError> {
    let mut guard = PanicGuard::new(&shared, "encode");
    let result = encode_worker_inner(backend.as_mut(), &shared);
    guard.disarm();
    result
}

fn encode_worker_inner(
    backend: &mut dyn EncodeBackend,
    shared: &ServiceShared,
) -> Result<(), VencError> {
    loop {
        let job = match next_work(shared)? {
            NextWork::Shutdown => return Ok(()),
            NextWork::Control(control) => {
                process_control(backend, control);
                continue;
            }
            NextWork::Job(job) => job,
        };

        let Job {
            stream,
            channel,
            input_bytes,
            frame,
        } = job;
        let (phys, len) = frame.slice(channel);
        let Some(phys) = phys else {
            let error = VencError::MissingFrameAddress { channel };
            shared.fail(&error);
            return Err(error);
        };
        if len != input_bytes {
            let error = VencError::InvalidFrame {
                channel,
                expected: input_bytes,
                actual: len,
            };
            shared.fail(&error);
            return Err(error);
        }
        let Some(input) = HantroInput::new(phys, len) else {
            let error = VencError::MissingFrameAddress { channel };
            shared.fail(&error);
            return Err(error);
        };
        let timestamp_ms = frame.timestamp_ms;
        let sequence = frame.sequence;
        let mut attempts = 0;
        let encoded = loop {
            attempts += 1;
            match backend.encode_frame(stream, input, ENCODE_TIMEOUT) {
                Err(VencError::Backend(HantroError::Status(H8290Status::BufferFull)))
                    if attempts < MAX_ENCODE_ATTEMPTS =>
                {
                    continue;
                }
                other => break other,
            }
        };
        drop(frame);
        match encoded {
            Ok(payload) => {
                let frame = EncodedFrame {
                    data: payload.data,
                    timestamp_ms,
                    sequence,
                    intra: payload.intra,
                    channel,
                };
                let mut state = shared.lock()?;
                if state.shutdown {
                    return Ok(());
                }
                let stream_state = &mut state.streams[stream];
                // A stream retired while this picture was in flight drops the
                // encoded frame instead of queueing it; the input lease was
                // released when the job was popped or at retirement.
                if !stream_state.retired {
                    stream_state.output.push_back(frame);
                    if stream_state.output.len() >= OUTPUT_QUEUE_CAPACITY {
                        let dropped = stream_state.input.len() as u64;
                        stream_state.input.clear();
                        stream_state.dropped_frames =
                            stream_state.dropped_frames.saturating_add(dropped);
                    }
                }
                drop(state);
                shared.cv.notify_all();
            }
            Err(VencError::Backend(HantroError::Status(H8290Status::BufferFull))) => {
                // Retries were exhausted: the encoder already incremented its
                // QP penalty and restarted the GOP, so drop this picture,
                // count it, and resynchronise on the next IDR instead of
                // treating a recoverable buffer overflow as a wedged core.
                let mut state = shared.lock()?;
                if let Some(stream) = state.streams.get_mut(stream) {
                    stream.dropped_frames = stream.dropped_frames.saturating_add(1);
                }
                drop(state);
            }
            Err(error) => {
                shared.fail(&error);
                return Err(error);
            }
        }
    }
}

struct WorkerThreads {
    capture: JoinHandle<CaptureExit>,
    encode: JoinHandle<Result<(), VencError>>,
}

struct ViSource {
    vi: Vi,
}

impl FrameSource for ViSource {
    fn start(&mut self) -> Result<(), VencError> {
        Ok(self.vi.capture_on()?)
    }

    fn next_frame(&mut self, timeout: Duration) -> Result<Option<SourceFrame>, VencError> {
        match self.vi.get_frame(timeout) {
            Ok(frame) => Ok(Some(SourceFrame::from_vi_frame(frame))),
            Err(ViError::Timeout(_)) => Ok(None),
            Err(error) => Err(error.into()),
        }
    }

    fn stop(&mut self) -> Result<(), VencError> {
        Ok(self.vi.capture_off()?)
    }
}

/// Frame source for a service sharing a daemon-managed capture.
///
/// Capture on/off is owned by the daemon, so this source never toggles it;
/// a capture that is off is an idle poll, not a failure.
struct SharedViSource {
    vi: Vi,
}

impl FrameSource for SharedViSource {
    fn start(&mut self) -> Result<(), VencError> {
        // Capture is daemon-owned in shared mode.
        Ok(())
    }

    fn next_frame(&mut self, timeout: Duration) -> Result<Option<SourceFrame>, VencError> {
        match self.vi.get_frame(timeout) {
            Ok(frame) => Ok(Some(SourceFrame::from_vi_frame(frame))),
            // Capture off is an idle poll for a shared service, not fatal.
            Err(ViError::Timeout(_) | ViError::CaptureInactive) => Ok(None),
            Err(error) => Err(error.into()),
        }
    }

    fn stop(&mut self) -> Result<(), VencError> {
        Ok(())
    }
}

/// Output buffer size needed for one encoded picture.
///
/// The allocation is half the luma area, at least 128 KiB, rounded up to an
/// 8-byte boundary. The synthetic probe and the hardware backend both use
/// this formula.
pub fn output_buffer_bytes(video: &EncoderConfig) -> usize {
    let luma = (video.width as usize).saturating_mul(video.height as usize);
    let size = (luma / 2).max(128 * 1024);
    (size + 7) & !7
}

struct HantroBackend {
    device: HantroDevice,
    pool: IonPool,
    /// Session slots; `None` after `destroy_session`, so live session
    /// indices never shift while streams come and go.
    sessions: Vec<Option<HantroSession>>,
    /// Output buffers paired one-to-one with `sessions`.
    outputs: Vec<Option<IonBuffer>>,
}

impl HantroBackend {
    fn new(device: HantroDevice, pool: IonPool) -> Self {
        Self {
            device,
            pool,
            sessions: Vec::new(),
            outputs: Vec::new(),
        }
    }
}

impl EncodeBackend for HantroBackend {
    fn create_session(&mut self, slot: usize, spec: &EncoderSpec) -> Result<usize, VencError> {
        if self.sessions.len() <= slot {
            self.sessions.resize_with(slot + 1, || None);
            self.outputs.resize_with(slot + 1, || None);
        }
        if self.sessions[slot].is_some() || self.outputs[slot].is_some() {
            return Err(VencError::WorkerFailed(format!(
                "encoder slot {slot} is already occupied"
            )));
        }
        let session = HantroSession::new(spec.video, spec.rc, &self.pool)?;
        let output = self.pool.alloc(output_buffer_bytes(&spec.video))?;
        let input_bytes = session.input_bytes();
        self.sessions[slot] = Some(session);
        self.outputs[slot] = Some(output);
        Ok(input_bytes)
    }

    fn encode_frame(
        &mut self,
        session: usize,
        input: HantroInput,
        timeout: Duration,
    ) -> Result<EncodedPayload, VencError> {
        let session_ref = self
            .sessions
            .get_mut(session)
            .and_then(|slot| slot.as_mut())
            .ok_or(VencError::UnknownEncoder(EncoderId(session)))?;
        let output = self
            .outputs
            .get_mut(session)
            .and_then(|slot| slot.as_mut())
            .ok_or(VencError::UnknownEncoder(EncoderId(session)))?;
        let done = self
            .device
            .encode_input(session_ref, input, output, timeout)?;
        let data = output
            .bytes()
            .get(..done.bytes)
            .ok_or(VencError::OutputTooLarge {
                bytes: done.bytes,
                capacity: output.len(),
            })?
            .to_vec();
        Ok(EncodedPayload {
            data,
            intra: done.intra,
        })
    }

    fn request_intra(&mut self, session: usize) {
        if let Some(session) = self
            .sessions
            .get_mut(session)
            .and_then(|slot| slot.as_mut())
        {
            session.request_intra();
        }
    }

    fn reconfigure(&mut self, session: usize, rc: RcConfig) -> Result<(), VencError> {
        let session = self
            .sessions
            .get_mut(session)
            .and_then(|slot| slot.as_mut())
            .ok_or(VencError::UnknownEncoder(EncoderId(session)))?;
        Ok(session.reconfigure(rc)?)
    }

    fn destroy_session(&mut self, session: usize) -> Result<(), VencError> {
        // Dropping the slots releases the session scratch and the output
        // buffer back to the ION pool; absent slots are already free.
        if let Some(slot) = self.sessions.get_mut(session) {
            *slot = None;
        }
        if let Some(slot) = self.outputs.get_mut(session) {
            *slot = None;
        }
        Ok(())
    }
}
fn validate_spec_geometry(
    specs: &[EncoderSpec],
    main: Resolution,
    sub: Resolution,
) -> Result<(), VencError> {
    for spec in specs {
        validate_video(&spec.video)
            .map_err(|error| VencError::Backend(HantroError::Encode(error)))?;
        let stride = if spec.video.input_row_length != 0 {
            spec.video.input_row_length
        } else {
            spec.video.width
        };
        let channel = match spec.channel {
            VideoChannel::Main => main,
            VideoChannel::Sub => sub,
        };
        if stride != channel.width || spec.video.height != channel.height {
            return Err(VencError::ChannelMismatch {
                channel: spec.channel,
                spec_width: spec.video.width,
                spec_height: spec.video.height,
                spec_stride: stride,
                channel_width: channel.width,
                channel_height: channel.height,
            });
        }
        if crate::h264::registers::input_bytes(stride, spec.video.height) == 0 {
            return Err(VencError::Backend(HantroError::Encode(
                EncoderError::InvalidConfig,
            )));
        }
    }
    Ok(())
}

/// Shared VENC capture/encode service.
pub struct VencService {
    shared: Arc<ServiceShared>,
    threads: Option<WorkerThreads>,
    /// Channel geometries captured at start; `add_encoder` validates later
    /// specs against these.
    geometry: (Resolution, Resolution),
    /// Whether this service owns VI capture (`start`) or polls a
    /// daemon-managed capture (`start_shared`).
    capture_owned: bool,
}

impl VencService {
    /// Starts capture and encoding for the given encoder specifications.
    ///
    /// The caller must configure the `Vi` channel geometry before calling this.
    /// The encoder specs are validated against those channel sizes before the
    /// Hantro core is opened. Startup then creates one session per spec, starts
    /// VI capture, and spawns the capture and encode workers. Empty specs,
    /// geometry mismatches, or startup failures return an error without
    /// leaving workers running.
    pub fn start(
        vi: Vi,
        pool: IonPool,
        specs: Vec<EncoderSpec>,
    ) -> Result<(Self, Vec<VencStream>), VencError> {
        if specs.is_empty() {
            return Err(VencError::NoEncoders);
        }
        let (main_geometry, sub_geometry) = vi.channel_geometry()?;
        validate_spec_geometry(&specs, main_geometry, sub_geometry)?;
        let device = HantroDevice::open()?;
        let backend: Box<dyn EncodeBackend> = Box::new(HantroBackend::new(device, pool));
        let source: Box<dyn FrameSource> = Box::new(ViSource { vi });
        Self::start_with_parts(source, backend, specs, main_geometry, sub_geometry)
    }

    fn start_with_parts(
        source: Box<dyn FrameSource>,
        backend: Box<dyn EncodeBackend>,
        specs: Vec<EncoderSpec>,
        main_geometry: Resolution,
        sub_geometry: Resolution,
    ) -> Result<(Self, Vec<VencStream>), VencError> {
        Self::start_parts(source, backend, specs, main_geometry, sub_geometry, true)
    }

    /// Starts a service that polls a daemon-managed capture.
    ///
    /// Unlike [`VencService::start`], this service never toggles VI capture:
    /// the caller owns capture for the daemon and must configure the channel
    /// geometry and start capture itself. The service polls frames and treats
    /// a capture that is off mid-run as idle (no frame, no error). Encoder
    /// specs are validated against the channel geometry before the Hantro
    /// core is opened; empty specs or geometry mismatches return an error
    /// without leaving workers running. More encoders can be attached later
    /// with [`VencService::add_encoder`].
    pub fn start_shared(
        vi: Vi,
        pool: IonPool,
        specs: Vec<EncoderSpec>,
    ) -> Result<(Self, Vec<VencStream>), VencError> {
        if specs.is_empty() {
            return Err(VencError::NoEncoders);
        }
        let (main_geometry, sub_geometry) = vi.channel_geometry()?;
        validate_spec_geometry(&specs, main_geometry, sub_geometry)?;
        let device = HantroDevice::open()?;
        let backend: Box<dyn EncodeBackend> = Box::new(HantroBackend::new(device, pool));
        let source: Box<dyn FrameSource> = Box::new(SharedViSource { vi });
        Self::start_shared_with_parts(source, backend, specs, main_geometry, sub_geometry)
    }

    fn start_shared_with_parts(
        source: Box<dyn FrameSource>,
        backend: Box<dyn EncodeBackend>,
        specs: Vec<EncoderSpec>,
        main_geometry: Resolution,
        sub_geometry: Resolution,
    ) -> Result<(Self, Vec<VencStream>), VencError> {
        Self::start_parts(source, backend, specs, main_geometry, sub_geometry, false)
    }

    fn start_parts(
        mut source: Box<dyn FrameSource>,
        mut backend: Box<dyn EncodeBackend>,
        specs: Vec<EncoderSpec>,
        main_geometry: Resolution,
        sub_geometry: Resolution,
        capture_owned: bool,
    ) -> Result<(Self, Vec<VencStream>), VencError> {
        if specs.is_empty() {
            return Err(VencError::NoEncoders);
        }
        let mut input_sizes = Vec::with_capacity(specs.len());
        for (slot, spec) in specs.iter().enumerate() {
            input_sizes.push(backend.create_session(slot, spec)?);
        }
        let mut streams = Vec::with_capacity(specs.len());
        for (spec, input_bytes) in specs.iter().zip(input_sizes) {
            streams.push(StreamState {
                channel: spec.channel,
                input_bytes,
                input: VecDeque::new(),
                output: VecDeque::new(),
                dropped_frames: 0,
                retired: false,
            });
        }
        let shared = Arc::new(ServiceShared::new(streams));
        if capture_owned {
            source.start()?;
        }
        let capture_shared = Arc::clone(&shared);
        let capture = spawn_worker("venc-capture", move || {
            capture_worker(source, capture_shared)
        })
        .map_err(|source| VencError::Spawn {
            role: "capture",
            source,
        })?;
        let encode_shared = Arc::clone(&shared);
        let encode =
            match spawn_worker("venc-encode", move || encode_worker(backend, encode_shared)) {
                Ok(handle) => handle,
                Err(source) => {
                    let _ = shared.begin_shutdown(None);
                    // Join the capture worker in both modes: a shared-mode
                    // spawn failure must not leave a thread holding a Vi clone.
                    if let Ok(mut exit) = capture.join()
                        && capture_owned
                    {
                        let _ = exit.source.stop();
                    }
                    return Err(VencError::Spawn {
                        role: "encode",
                        source,
                    });
                }
            };
        let handles = specs
            .iter()
            .enumerate()
            .map(|(index, spec)| VencStream {
                id: EncoderId(index),
                channel: spec.channel,
                shared: Arc::clone(&shared),
            })
            .collect();
        Ok((
            Self {
                shared,
                threads: Some(WorkerThreads { capture, encode }),
                geometry: (main_geometry, sub_geometry),
                capture_owned,
            },
            handles,
        ))
    }

    /// Stops both workers, releases their queued frames, and stops VI capture.
    ///
    /// Idempotent. Returns the first worker or capture-stop error.
    pub fn stop(&mut self) -> Result<(), VencError> {
        let Some(threads) = self.threads.take() else {
            return Ok(());
        };
        let _ = self.shared.begin_shutdown(None);
        let encode_result = match threads.encode.join() {
            Ok(result) => result,
            Err(_) => Err(VencError::WorkerPanicked { role: "encode" }),
        };
        let (mut source, capture_result) = match threads.capture.join() {
            Ok(exit) => (Some(exit.source), exit.result),
            Err(_) => (None, Err(VencError::WorkerPanicked { role: "capture" })),
        };
        let stop_result = match source.as_mut() {
            // A shared service never owns capture, so it never toggles it.
            Some(source) if self.capture_owned => source.stop(),
            _ => Ok(()),
        };
        if let Ok(mut state) = self.shared.state.lock() {
            state.shutdown = true;
            state.fatal = None;
            for stream in &mut state.streams {
                stream.input.clear();
                stream.output.clear();
            }
        }
        self.shared.cv.notify_all();
        encode_result?;
        capture_result?;
        stop_result
    }

    /// Signals the workers to wind down and drops the join handles without
    /// waiting for the workers.
    ///
    /// Unlike [`VencService::stop`], this never blocks: the workers observe
    /// the shutdown signal and finish in the background, releasing their
    /// queued frames and backend sessions asynchronously. Handles created
    /// from this service return [`VencError::StreamClosed`] once the workers
    /// have wound down. Dropping the service afterwards has nothing left to
    /// join.
    pub fn detach(mut self) {
        let _ = self.shared.begin_shutdown(None);
        self.threads = None;
    }

    /// Attaches one more encoder to this service.
    ///
    /// The spec is validated against the service's channel geometries, the
    /// encode worker creates the session, and the returned handle consumes
    /// frames from that session. New streams are appended to the end of the
    /// service's stream table, so positions handed out by `start` and
    /// `start_shared` are never reused and positions of removed streams stay
    /// reserved. Returns [`VencError::StreamClosed`] once the service is
    /// stopped or shut down, and [`VencError::WorkerFailed`] if the encode
    /// worker has already failed.
    pub fn add_encoder(&mut self, spec: EncoderSpec) -> Result<VencStream, VencError> {
        validate_spec_geometry(&[spec], self.geometry.0, self.geometry.1)?;
        let channel = spec.channel;
        let (reply, response) = mpsc::sync_channel(1);
        let index = {
            let mut state = self.shared.lock()?;
            if let Some(message) = &state.fatal {
                return Err(VencError::WorkerFailed(message.clone()));
            }
            if state.shutdown {
                return Err(VencError::StreamClosed);
            }
            let index = state.streams.len();
            state.controls.push_back(ControlMessage::AddEncoder {
                slot: index,
                spec,
                reply,
            });
            index
        };
        self.shared.cv.notify_all();
        let input_bytes = match response.recv_timeout(CONTROL_TIMEOUT) {
            Ok(result) => result?,
            Err(mpsc::RecvTimeoutError::Timeout) => {
                self.retire_orphan_session(index);
                return Err(VencError::Timeout(CONTROL_TIMEOUT));
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                return Err(VencError::WorkerFailed(
                    "encoder worker stopped before replying".into(),
                ));
            }
        };
        {
            let mut state = self.shared.lock()?;
            if state.shutdown {
                // The session is released when the backend drops with the
                // worker; no table entry is added for a closed service.
                return Err(VencError::StreamClosed);
            }
            debug_assert_eq!(state.streams.len(), index);
            state.streams.push(StreamState {
                channel,
                input_bytes,
                input: VecDeque::new(),
                output: VecDeque::new(),
                dropped_frames: 0,
                retired: false,
            });
        }
        self.shared.cv.notify_all();
        Ok(VencStream {
            id: EncoderId(index),
            channel,
            shared: Arc::clone(&self.shared),
        })
    }

    /// Detaches one encoder stream from this service.
    ///
    /// The stream's handle methods return [`VencError::StreamClosed`], its
    /// queued frames are released, and the encode worker frees the session
    /// and its output buffer. Other streams keep encoding undisturbed. The
    /// stream's position in the service's stream table stays reserved and is
    /// never handed out again. Returns [`VencError::UnknownEncoder`] for ids
    /// never assigned or already removed, and [`VencError::StreamClosed`]
    /// once the service is stopped or shut down.
    pub fn remove_encoder(&mut self, id: EncoderId) -> Result<(), VencError> {
        let index = id.index();
        let (reply, response) = mpsc::sync_channel(1);
        {
            let mut state = self.shared.lock()?;
            if let Some(message) = &state.fatal {
                return Err(VencError::WorkerFailed(message.clone()));
            }
            if state.shutdown {
                return Err(VencError::StreamClosed);
            }
            match state.streams.get_mut(index) {
                Some(stream) if !stream.retired => {
                    stream.retired = true;
                    stream.input.clear();
                    stream.output.clear();
                }
                _ => return Err(VencError::UnknownEncoder(id)),
            }
            state.controls.push_back(ControlMessage::RemoveEncoder {
                stream: index,
                reply,
            });
        }
        self.shared.cv.notify_all();
        match response.recv_timeout(CONTROL_TIMEOUT) {
            Ok(result) => result,
            Err(mpsc::RecvTimeoutError::Timeout) => Err(VencError::Timeout(CONTROL_TIMEOUT)),
            Err(mpsc::RecvTimeoutError::Disconnected) => Err(VencError::WorkerFailed(
                "encoder worker stopped before replying".into(),
            )),
        }
    }

    /// Queue a removal for a session the worker may still create after an
    /// add reply timed out. The reply receiver is dropped immediately, so the
    /// worker's result goes nowhere; the queued removal retires the orphan
    /// once the pending addition is processed.
    fn retire_orphan_session(&self, session: usize) {
        let (reply, _) = mpsc::sync_channel(1);
        if let Ok(mut state) = self.shared.state.lock() {
            state.controls.push_back(ControlMessage::RemoveEncoder {
                stream: session,
                reply,
            });
        }
        self.shared.cv.notify_all();
    }
}

impl Drop for VencService {
    fn drop(&mut self) {
        let _ = self.stop();
    }
}

/// Consumer handle for one encoder stream.
pub struct VencStream {
    id: EncoderId,
    channel: VideoChannel,
    shared: Arc<ServiceShared>,
}

impl VencStream {
    fn checked_index(&self, state: &ServiceState) -> Result<usize, VencError> {
        let index = self.id.index();
        if index < state.streams.len() {
            Ok(index)
        } else {
            Err(VencError::UnknownEncoder(self.id))
        }
    }

    /// Identifier of this stream within its service.
    pub fn id(&self) -> EncoderId {
        self.id
    }

    /// Channel this stream encodes.
    pub fn channel(&self) -> VideoChannel {
        self.channel
    }

    /// Wait up to `timeout` for the next encoded frame.
    pub fn recv_timeout(&self, timeout: Duration) -> Result<EncodedFrame, VencError> {
        let started = Instant::now();
        let mut state = self.shared.lock()?;
        let index = self.checked_index(&state)?;
        loop {
            if state.streams[index].retired {
                return Err(VencError::StreamClosed);
            }
            if let Some(frame) = state.streams[index].output.pop_front() {
                drop(state);
                self.shared.cv.notify_all();
                return Ok(frame);
            }
            if let Some(message) = &state.fatal {
                return Err(VencError::WorkerFailed(message.clone()));
            }
            if state.shutdown {
                return Err(VencError::StreamClosed);
            }
            let elapsed = started.elapsed();
            if elapsed >= timeout {
                return Err(VencError::Timeout(timeout));
            }
            let remaining = timeout.saturating_sub(elapsed);
            let (guard, _) = self
                .shared
                .cv
                .wait_timeout(state, remaining)
                .map_err(|_| VencError::LockPoisoned)?;
            state = guard;
        }
    }

    /// Return the next encoded frame if one is already queued.
    pub fn try_recv(&self) -> Result<Option<EncodedFrame>, VencError> {
        let mut state = self.shared.lock()?;
        let index = self.checked_index(&state)?;
        if state.streams[index].retired {
            return Err(VencError::StreamClosed);
        }
        if let Some(frame) = state.streams[index].output.pop_front() {
            drop(state);
            self.shared.cv.notify_all();
            return Ok(Some(frame));
        }
        if let Some(message) = &state.fatal {
            return Err(VencError::WorkerFailed(message.clone()));
        }
        if state.shutdown {
            return Err(VencError::StreamClosed);
        }
        Ok(None)
    }

    /// Request that the next encoded frame on this stream is an IDR/intra frame.
    pub fn request_intra(&self) -> Result<(), VencError> {
        let mut state = self.shared.lock()?;
        let index = self.checked_index(&state)?;
        if state.streams[index].retired {
            return Err(VencError::StreamClosed);
        }
        if let Some(message) = &state.fatal {
            return Err(VencError::WorkerFailed(message.clone()));
        }
        if state.shutdown {
            return Err(VencError::StreamClosed);
        }
        let already_queued = state.controls.iter().any(|control| {
            matches!(control, ControlMessage::RequestIntra { stream } if *stream == index)
        });
        if !already_queued {
            state
                .controls
                .push_back(ControlMessage::RequestIntra { stream: index });
        }
        drop(state);
        self.shared.cv.notify_all();
        Ok(())
    }

    /// Apply new rate-control and GOP settings from the next frame on.
    ///
    /// Blocks until the encode worker validates the configuration and returns
    /// its result, or returns [`VencError::Timeout`] after two seconds. A
    /// rejected configuration leaves the stream running with its previous
    /// settings.
    pub fn reconfigure(&self, rc: RcConfig) -> Result<(), VencError> {
        self.reconfigure_timeout(rc, CONTROL_TIMEOUT)
    }

    fn reconfigure_timeout(&self, rc: RcConfig, timeout: Duration) -> Result<(), VencError> {
        let (reply, response) = mpsc::sync_channel(1);
        {
            let mut state = self.shared.lock()?;
            let index = self.checked_index(&state)?;
            if state.streams[index].retired {
                return Err(VencError::StreamClosed);
            }
            if let Some(message) = &state.fatal {
                return Err(VencError::WorkerFailed(message.clone()));
            }
            if state.shutdown {
                return Err(VencError::StreamClosed);
            }
            state.controls.push_back(ControlMessage::Reconfigure {
                stream: index,
                rc,
                reply,
            });
        }
        self.shared.cv.notify_all();
        match response.recv_timeout(timeout) {
            Ok(result) => result,
            Err(mpsc::RecvTimeoutError::Timeout) => Err(VencError::Timeout(timeout)),
            Err(mpsc::RecvTimeoutError::Disconnected) => Err(VencError::WorkerFailed(
                "encoder worker stopped before replying".into(),
            )),
        }
    }

    /// Number of input frames dropped for this stream because its queue was
    /// full or its picture did not fit the encoder output buffer after retries.
    ///
    /// Returns 0 if the service state lock is poisoned.
    pub fn dropped_frames(&self) -> u64 {
        self.shared
            .state
            .lock()
            .map(|state| match state.streams.get(self.id.index()) {
                Some(stream) if !stream.retired => stream.dropped_frames,
                _ => 0,
            })
            .unwrap_or(0)
    }
}

#[cfg(test)]
mod tests;
