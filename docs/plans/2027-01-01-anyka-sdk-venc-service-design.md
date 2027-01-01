# Anyka SDK VENC capture/encode service — design

Date: 2027-01-01
Status: accepted for implementation
Parent design: `docs/plans/2026-12-31-anyka-sdk-rust-design.md`
Parent plan: `docs/plans/2026-12-31-anyka-sdk-rust.md` (Phase 3 service remainder)
Reference evidence: `docs/reference/anyka-codec-deep-dive.md`, `docs/reference/anyka-sdk-inventory.md`

## Intent

The H.264/Hantro backend and the VI capture session both work on the bench
camera, but they are not connected. This phase adds the service that pulls
leased VI frames, distributes them to main/sub encoder sessions, serializes
access to the single Hantro core, and exposes owned encoded frames with
controls. The service stays inside `anyka-sdk` and knows nothing about the
daemon protocol.

## Goals

- Hand a captured `ViFrame` to the Hantro encoder without copying the input
  image: the encoder receives a physical address and length for the selected
  main or sub slice.
- Keep one capture worker and one encode worker. The capture worker owns the
  `Vi` session; the encode worker owns the Hantro device and all encoder
  sessions.
- Give each encoder a bounded input queue and a bounded output queue. Input
  overflow drops the newest frame for that encoder and counts it; output
  backpressure blocks the encode worker so an encoded frame is not discarded
  on the way to the caller.
- Release a `ViFrame` lease only after every encoder that received it has
  finished with it.
- Provide `EncodedFrame` values carrying owned Annex B bytes, the VI
  timestamp, the VI sequence number, the intra/P frame type, and the channel.
- Provide per-stream `request_intra` and synchronous `reconfigure` controls.
  A rejected reconfiguration returns an error to its caller without killing
  the stream.
- Preserve the vendor's worker settings where they matter: threads are named,
  request the 200 KiB stack and SCHED_RR priority 90 used by the shipped
  encoder service, and stop cleanly from both normal shutdown and failure.
- Extend `venc_probe` with a camera mode that captures from VI, encodes both
  channels, writes Annex B files, exercises controls, and supports repeated
  open/encode/close cycles.

## Non-goals

- Daemon object tokens, IPC wire formats, or `handlers_venc.c` request
  parsing. Those belong to the daemon integration phase.
- Dynamic per-stream request/cancel while the service is running. The service
  accepts a fixed set of encoder specs at start and stops as a unit; dynamic
  stream binding is deferred until the daemon's object lifetime is designed.
- Changing the H.264 bitstream, SPS/PPS, rate-control algorithm, or Hantro
  register sequence.
- OSD, audio, ISP live controls, or replacing the C daemon.
- A software fallback encoder or another FFI dependency.

## API

`venc::service` is re-exported from `venc`:

```rust
pub enum VideoChannel { Main, Sub }

pub struct EncoderSpec {
    pub channel: VideoChannel,
    pub video: EncoderConfig,
    pub rc: RcConfig,
}

pub struct EncodedFrame { /* private data */ }
impl EncodedFrame {
    pub fn data(&self) -> &[u8];
    pub fn into_data(self) -> Vec<u8>;
    pub fn timestamp_ms(&self) -> u64;
    pub fn sequence(&self) -> u64;
    pub fn is_intra(&self) -> bool;
    pub fn channel(&self) -> VideoChannel;
}

pub struct VencService { /* private */ }
impl VencService {
    pub fn start(vi: Vi, pool: IonPool, specs: Vec<EncoderSpec>)
        -> Result<(Self, Vec<VencStream>), VencError>;
    pub fn stop(&mut self) -> Result<(), VencError>;
}

pub struct VencStream { /* private */ }
impl VencStream {
    pub fn id(&self) -> EncoderId;
    pub fn channel(&self) -> VideoChannel;
    pub fn recv_timeout(&self, timeout: Duration) -> Result<EncodedFrame, VencError>;
    pub fn try_recv(&self) -> Result<Option<EncodedFrame>, VencError>;
    pub fn request_intra(&self) -> Result<(), VencError>;
    pub fn reconfigure(&self, rc: RcConfig) -> Result<(), VencError>;
    pub fn dropped_frames(&self) -> u64;
}
```

`VencError` carries startup and runtime failures: `Capture(ViError)`,
`Backend(HantroError)`, `Ion(IonError)`, `Spawn`, `NoEncoders`,
`InvalidFrame`, `StreamClosed`, `Timeout`, `WorkerFailed(String)`, and
`WorkerPanicked`. Fatal worker errors are recorded as a string for every
stream consumer and returned with their typed source by `stop`.

`VencStream` handles are created by `start`; the service retains ownership of
the worker join handles and must be stopped or dropped. After stop, calls on
the handles return `StreamClosed`. Calls on a handle while the worker is
running are thread-safe.

## Zero-copy input bridge

`ViFrame` already owns the slot lease and exposes main/sub byte slices. Add a
`pub(crate)` physical address helper on the frame lease (`phys_at(offset)`),
which computes the slot physical base plus the byte offset with checked
conversion. The main input starts at the slot base and the sub input starts at
`main_len`.

`HantroDevice::encode` currently accepts only `&IonBuffer`. Keep that public
wrapper and add an internal `HantroInput { phys, len }` plus an internal
`encode_input` path used by the service. The existing `HantroSession` keeps
the encoder state and scratch allocation; `HantroSession::input_bytes()`
exposes the expected input size. The service validates that the selected
frame slice length equals that expected size before programming the core.

Add `HantroBackend`, the real implementation of the service's encode
backend, which owns the `HantroDevice`, the `IonPool`, one `HantroSession` per
encoder, and one output `IonBuffer` per encoder. Its output buffer size is the
same `luma / 2`, minimum 128 KiB, 8-byte-aligned formula used by the existing
synthetic `venc_probe`.

## Workers and queues

Each service has exactly two workers:

- **Capture worker** owns the `Vi` through a `FrameSource` implementation.
  It calls `get_frame` with a short timeout, wraps the returned lease in a
  `SourceFrame`, and offers a clone to every encoder's input queue. A queue
  holds at most two frames; when full, that encoder's copy is dropped and its
  `dropped_frames` counter increments. The worker then drops its own clone.
  Because every queue entry and the currently encoding frame hold a clone of
  the same `ViFrame`, the V4L2 slot is not requeued until the last encoder
  copy is gone.
- **Encode worker** owns the `HantroBackend`. It processes pending control
  messages, round-robins across encoders with queued frames, validates the
  selected slice, calls the backend, and pushes the copied output into that
  stream's output queue. If the output queue (capacity four) is full, the
  worker waits for a consumer to make room; new input frames then overflow
  the input queues and are counted as drops. This keeps encoded frames in
  order and avoids silently corrupting the H.264 stream.

Both queues use the service mutex and condition variable; there is no unbounded
hot-path queue. `EncoderSpec` is immutable after start. Output data is copied
once from the reusable Hantro output buffer into the owned `EncodedFrame`,
matching the parent design's retained copy boundary.

## Controls and encoder policy

- `request_intra` queues an IDR request; the encode worker applies it to the
  next encoded frame.
- `reconfigure` queues a rate-control/GOP change with a one-shot reply. The
  caller receives the backend's validation result synchronously. A rejected
  config is local to that control call; the stream keeps using its previous
  settings.
- The H.264 backend is deterministic and always uses the size-control path.
  The vendor's scene-check switch is effectively off and `METHOD_ISIZE_CTRL`
  is always in effect, so this phase exposes no no-op scene/method knobs. GOP
  and bitrate are carried in `RcConfig`.
- `request_intra` and `reconfigure` return `StreamClosed` after stop. Runtime
  encode/capture failures make the whole service fatal because they indicate a
  wedged or unusable hardware owner; the owning process can then be restarted
  by the supervisor, matching the crash-only model.

## Lifecycle and ownership

`VencService::start` validates that at least one encoder is specified, opens
the Hantro backend and creates all sessions/output buffers, calls
`Vi::capture_on`, and only then spawns the workers. Startup failures are
returned synchronously without leaving worker threads behind.

`stop` sets the shutdown flag, wakes waiters, clears queued input/output and
pending control replies, joins the encode worker first and the capture worker
second, and then calls `capture_off` on the returned capture source. The
encode worker must have dropped every `ViFrame` clone before `capture_off`,
otherwise it would fail with `FramesOutstanding`. `Drop` performs the same
shutdown and ignores errors. Capture errors, encode errors, and `capture_off`
errors are returned by `stop` with their typed source; consumers see only the
recorded worker message.

Worker threads use the vendor encoder service's settings: a 200 KiB stack
(the shipped `ANYKA_THREAD_NORMAL_STACK_SIZE`) and best-effort SCHED_RR
priority 90 (`0x5a`). Priority setup lives in a small `sys::thread` helper; a
host without scheduling permission still runs the threads with the requested
stack size, while the camera daemon runs as root.

## Testing

Host tests use the service's internal `FrameSource` and `EncodeBackend` traits.
`VencService::start_with_parts` (test-only) accepts fakes and proves:

- main and sub streams receive the same leased frame, each with its own
  channel input address/length and its own output metadata;
- a frame lease is not released while an encoder is still working and is
  released only after the last encoder copy is dropped;
- a full input queue drops newest frames and increments the drop counter
  without stalling capture;
- a full output queue blocks the encode worker rather than losing data;
- `request_intra` affects the next frame and `reconfigure` is synchronous,
  rejecting an invalid config without stopping the stream;
- normal stop, stop after a worker error, repeated stop, and `Drop` all join
  workers and stop capture;
- fatal capture/backend errors reach every stream as `WorkerFailed` and are
  returned by `stop`.

`vi` gets a host test for the frame physical address helper. The existing
H.264/Hantro tests and the synthetic `venc_probe` path remain unchanged.

## Hardware validation

Extend `venc_probe` with a camera mode (default synthetic mode unchanged):
`venc_probe --vi <sensor-config> <output-prefix> [cycles] [frames]`.
Each cycle opens `Vi`, configures 1280x720 main and 640x360 sub, starts the
service with both encoders, receives both streams, and writes
`<output-prefix>-main.h264` and `<output-prefix>-sub.h264`. It prints frame
metadata, intra flags, dropped counts, and ION free/capacity per cycle.

Run with the user's camera daemon stopped. Verify both files decode with
ffprobe/ffmpeg, frame counts and resolutions match, requested IDR/GOP/bitrate
changes take effect, repeated open/encode/close cycles (including RSS/fd/map
checks) do not leak or wedge, and `vendor-daemon` recovers afterwards.

## Risks and mitigations

- **Queue overflow can drop input frames.** Counted and exposed; hardware
  probe checks steady-state drops and decode continuity.
- **Output backpressure can stall encoding.** Intentional to preserve stream
  order; callers must consume frames. `request_intra`/`reconfigure` can wait
  behind a full output queue, so the daemon consumer should not hold a control
  call while it is the only reader.
- **Input/config length mismatch can encode wrong bytes.** The service checks
  the exact channel slice length against the encoder session and fails the
  service if they disagree.
- **SCHED_RR may be unavailable on a host.** Thread creation still succeeds
  with the stack size; the camera runs as root and uses the vendor priority.
- **Stack overflow on the 200 KiB stacks.** Hardware probe exercises both
  workers; if the runtime stack is insufficient, raise the stack constant with
  a recorded design deviation.
- **Shared Hantro device tear-down ordering.** The encode worker owns the
  device and sessions, and is joined before `capture_off`; the service never
  shares a session across workers.

## Deferred

- Dynamic per-stream request/cancel and per-encoder open/close after start.
- Daemon token mapping, stream handle table, and IPC command handlers.
- Removing the copy from Hantro's output buffer to `EncodedFrame`.
- OSD and audio paths.

