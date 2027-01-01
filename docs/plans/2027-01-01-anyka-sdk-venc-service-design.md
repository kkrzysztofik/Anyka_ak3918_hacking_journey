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
  main or sub channel slice.
- Keep one capture worker and one encode worker. The capture worker owns the
  `Vi` session; the encode worker owns the Hantro device and all encoder
  sessions.
- Give each encoder a bounded input queue and a bounded output queue. Input
  overflow drops the newest frame for that encoder and counts it; a full
  output queue makes the encode worker skip that stream without discarding an
  encoded frame while other streams continue. Dispatch also drops frames for a
  full-output stream and the encoder clears its queued input when an output
  queue fills, releasing capture leases.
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
- **Encode worker** owns the `HantroBackend`. Each loop it processes pending
  control messages, then round-robins across encoders that have queued input
  **and** room in their output queue (capacity four), validates the selected
  slice, calls the backend, and pushes the copied output. A stream whose
  output queue is full is skipped while other streams continue. Dispatch
  drops new frames for such a stream and counts them, and when a push fills
  the output queue the worker clears that stream’s queued input and counts
  those frames as drops. Releasing those leases keeps stalled consumers from
  exhausting the four VI slots. If no stream can be served, the worker waits
  on the condition variable and rechecks controls on every wake. This
  preserves per-stream frame order, never discards an encoded frame, and
  prevents one stalled consumer from stalling the other stream or control
  processing.

Both queues use the service mutex and condition variable; there is no unbounded
hot-path queue. `EncoderSpec` is immutable after start. Output data is copied
once from the reusable Hantro output buffer into the owned `EncodedFrame`,
matching the parent design's retained copy boundary.

## Controls and encoder policy

- `request_intra` queues an IDR request; the encode worker applies it to the
  next encoded frame.
- `reconfigure` queues a rate-control/GOP change with a one-shot reply. The
  caller receives the backend's validation result synchronously, or
  `VencError::Timeout` after two seconds. A rejected config is local to that
  control call; the stream keeps using its previous settings.
- A `BufferFull` encoder status is retried on the same leased frame up to
  four attempts. The encoder raises QP and restarts the GOP after each
  overflow, so an exhausted retry drops and counts that picture and the
  service continues; the next picture is an IDR.
- The H.264 backend is deterministic and always uses the size-control path.
  The vendor's scene-check switch is effectively off and `METHOD_ISIZE_CTRL`
  is always in effect, so this phase exposes no no-op scene/method knobs. GOP
  and bitrate are carried in `RcConfig`.
- `request_intra` and `reconfigure` return `StreamClosed` after stop. Runtime
  encode/capture failures other than an exhausted `BufferFull` retry make the
  whole service fatal because they indicate a wedged or unusable hardware
  owner; the owning process can then be restarted by the supervisor, matching
  the crash-only model.

## Lifecycle and ownership

`VencService::start` validates that at least one encoder is specified, checks
each spec's input size against the configured `Vi` main/sub channel lengths
before touching hardware, opens the Hantro backend and creates all
sessions/output buffers, calls `Vi::capture_on`, and only then spawns the
workers. Startup failures are returned synchronously without leaving worker
threads behind.

`stop` sets the shutdown flag, wakes waiters, clears queued input and pending
control replies, joins the encode worker first and the capture worker second,
then clears queued output and calls `capture_off` on the returned capture
source. A fatal shutdown leaves already-encoded output frames drainable until
`stop` clears them. The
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
- a full output queue skips that stream without losing encoded data while
  the other stream keeps delivering frames and controls stay responsive; the
  stalled stream drops input frames, clears queued input when the queue fills,
  and releases its capture leases; a four-slot fake source stays live with
  three streams when two consumers stall;
- `request_intra` affects the next frame and `reconfigure` is synchronous and
  bounded, rejecting an invalid config without stopping the stream;
- geometry and stride mismatches are rejected before startup, including
  equal-byte layouts and oversized dimensions; an exhausted `BufferFull`
  retry counts and drops only that picture so the stream continues;
- normal stop, stop after a worker error, repeated stop, and `Drop` all join
  workers and stop capture;
- fatal capture/backend errors and worker panics reach every stream as
  `WorkerFailed`, leave already-encoded frames drainable, and are returned by
  `stop`; after `stop`, handles report `StreamClosed`.

`vi` gets host tests for the frame physical address helper and configured
channel geometry. The existing H.264/Hantro tests and the synthetic
`venc_probe` path remain unchanged except for sharing the
output-buffer-size helper.

## Hardware validation

Extend `venc_probe` with a camera mode (default synthetic mode unchanged):
`venc_probe --vi <sensor-config> <output-prefix> [cycles] [frames]`.
Each cycle opens `Vi`, configures 1280x720 main and 640x360 sub, starts the
service with both encoders, receives both streams, and writes
`<output-prefix>-main.h264` and `<output-prefix>-sub.h264`. It prints frame
metadata, intra flags, dropped counts, ION free/capacity, and worker scheduling
per cycle. It verifies `request_intra` before reconfiguring the GOP, reads
final drop counters after stopping the workers, fails on any drop or ION leak,
drains both streams even past the requested frame count so one full queue
cannot block the other, and keeps the synthetic mode unchanged.

Run with the user's camera daemon stopped. Verify both files decode with
ffprobe/ffmpeg, frame counts and resolutions match, requested IDR/GOP/bitrate
changes take effect, repeated open/encode/close cycles (including RSS/fd/map
checks) do not leak or wedge, and `vendor-daemon` recovers afterward.

## Risks and mitigations

- **Queue overflow can drop input frames.** Counted and exposed; hardware
  probe checks steady-state drops and decode continuity.
- **A stream consumer can stop reading its output queue.** The encode worker
  skips that stream and continues serving the other streams; dispatch drops
  and counts input for it, and the worker clears queued input when the output
  queue fills so no capture leases are retained behind the stalled consumer.
  Output frames already encoded for it remain in order.
- **Input/config length mismatch can encode wrong bytes.** `start` checks every
  encoder spec against the configured `Vi` channel lengths before opening the
  Hantro core; a runtime slice check remains as a defensive backstop.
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

## Implementation outcome

Implemented and validated on 2027-01-01, with Claude review follow-ups on
2027-01-02; commits `f3ee772b` through the final commit on
`feat/anyka-sdk-venc-service`.

- Zero-copy bridge: `ViFrame::phys_at` computes the main/sub physical slice
  address with a checked offset, and `HantroInput` feeds
  `HantroDevice::encode_input` without copying the captured image.
- Service: `venc::service` provides `VencService`, `VencStream`, `EncoderSpec`,
  `EncodedFrame`, and `VencError`, with one capture worker, one encode worker,
  bounded per-encoder input (2) and output (4) queues, drop accounting,
  round-robin dispatch, per-stream output-queue skipping, bounded synchronous
  controls, retry/drop handling, fatal-error propagation, and clean
  `stop`/`Drop` ordering. `output_buffer_bytes` is the shared output-size
  helper.
- Threads: `sys::thread` names the workers, requests the vendor 200 KiB stack,
  and applies best-effort SCHED_RR priority 90.
- Probe: `venc_probe` preserves synthetic mode and adds camera mode plus
  repeated cycles, per-cycle ION baseline checks, and control coverage.

### Validation evidence

Host: 188 `anyka-sdk` tests pass (28 service tests), Clippy `-D warnings`, fmt
check, rustdoc `-D warnings`, and the ARM release build of the library,
`venc_probe`, and `vi_probe`.

Final camera run after PR review fixes (bench camera `192.168.2.198`,
`vendor-daemon` disabled via `/tmp/supctl` and restored afterward):
`venc_probe --vi /data/sensor /tmp/venc_review 3 75` exited 0 and a separate
1-cycle 12-frame check also exited 0. Each cycle produced 75 main and 75 sub
frames with 7/2 intra frames, 0 drops, and ION `free_bytes`=25,165,824 bytes
(equal to capacity and baseline). `request_intra` was satisfied at main frame
6 each cycle before any reconfigure; a valid reconfigure to 1,500,000 bps and
GOP 12 was accepted afterward; an invalid `fps_num=0` reconfigure was rejected
without stopping the stream. Both workers reported `SCHED_RR` policy 2 with
rt_priority 90. Both downloaded files decoded with ffmpeg (RC 0), 225 frames
each, Constrained Baseline, 1280x720 and 640x360 at 25 fps. Main keyframes
were at relative frames 1, 6, 18, 30, 42, 54, 66 per cycle (21 total) with
1.555 Mbps payload; sub keyframes were at 1 and 51 (6 total) with 0.498 Mbps.
fd=9, maps=28, and VmRSS=912 kB were steady after warmup. After restore,
`vendor-daemon` and `onvif-rust` were running, frame sockets existed, and
diagnostics reported `status=healthy`, no degraded services, frame age 29 ms.

### Deviations and review follow-ups

- Real `ViSource`, `HantroBackend`, and public `VencService::start` were wired
  during the service-core task rather than the later wiring task; the later
  task added `sys::thread` settings and host assertions.
- Camera mode requires at least 12 frames and appends all cycles to the same
  `<prefix>-main.h264`/`<prefix>-sub.h264` files; defaults are 1 cycle and 50
  frames. Synthetic mode `venc_probe [output.h264] [frames]` is unchanged.
- `VencError` carries defensive variants beyond the API sketch:
  `UnknownEncoder`, `MissingFrameAddress`, `LockPoisoned`,
  `OutputTooLarge`, and `ChannelMismatch`.
- The first fresh branch review found no Critical issues and fixed `BufferFull`
  retry, worker panic propagation, truncated backend output, coalesced
  `request_intra` messages, the drop-on-spawn source contract, and tests for
  capture errors, output resume, worker panics, BufferFull retries, and
  controls after stop.
- The Claude Code review found no Critical issues and four Important findings,
  all fixed: the encode worker skips a stream whose output queue is full so
  other streams and controls continue; exhausted `BufferFull` retries drop and
  count only that picture and continue; `reconfigure` has a two-second
  deadline; and `start` checks spec geometry against the configured `Vi`
  channel lengths before opening the Hantro core. Minor follow-ups: fatal
  shutdown keeps encoded output drainable until `stop`; the probe fails on any
  drop and drains both streams past the requested count; production
  `SourceFrame` stores `Option<ViFrame>` without a type-erased guard;
  `output_buffer_bytes` is shared with the synthetic probe; notifications occur
  after unlocking; poison fallbacks are documented; and worker scheduler
  policy/priority is printed and verified on the camera.
- The Copilot and CodeRabbit reviews found no Critical issues and five
  overlapping findings, all fixed: geometry validation now checks the
  normalized VI width/height and effective input stride through
  `validate_video`, rejects equal-byte layouts such as 960x960 against
  1280x720, and uses checked `input_bytes` arithmetic; a full-output stream
  drops input in dispatch and clears queued input when its output queue fills,
  releasing capture leases (with four-slot three-stream tests including
  staggered stalls at different times); `stop` clears
  the fatal message so retained handles report `StreamClosed`; the probe reads
  final drop counters after stopping and verifies the forced IDR before the
  GOP reconfigure with backlog allowance.
- The implementation plan `docs/plans/2027-01-01-anyka-sdk-venc-service.md`
  remains in place: repository rule 1 requires explicit written permission to
  delete a file. It is pending retirement.

