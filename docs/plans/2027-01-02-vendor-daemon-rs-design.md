# Rust vendor-daemon core (Phase 6a) — Design

**Date:** 2027-01-02
**Status:** Approved (operator approved 2027-01-02; separate daemon retained for Phase 6)
**Parent plan:** [2026-12-31-anyka-sdk-rust.md](2026-12-31-anyka-sdk-rust.md) (Phase 6)
**Parent design:** [2026-12-31-anyka-sdk-rust-design.md](2026-12-31-anyka-sdk-rust-design.md)

## Goal

Start Phase 6 by building the hardware-independent core of a new
`cross-compile/vendor-daemon-rs` crate while keeping the C daemon as the
production daemon. The core must preserve the existing control protocol,
shared-memory ring layout, object-token/epoch checks, lifecycle rules, and
push timestamp policy. Hardware handlers, the daemon binary, cutover, and
soak are later slices.

## Why Phase 6 is split

The C daemon is ~5,400 lines across protocol, ring, lifecycle, three push
workers, push/sound policy, and hardware handlers. The merged SDK already
covers VI/VENC/OSD/AI/AO/AAC, but it does not expose the daemon's ISP command
surface, and `VencService` currently owns `Vi` while the daemon needs one VI
shared with OSD, ISP, and the encoder stream handles. Porting protocol/ring
logic together with those hardware changes would mix easily host-tested behavior
with unvalidated SDK refactoring.

Phase 6 is therefore delivered as:

1. **6a (this slice):** `vendor-daemon-rs` library core — wire protocol,
   shared-memory ring, object tokens, socket/lifecycle server, frame
   notification plumbing, and push timestamp policy. Host tests only; the
   crate is not deployed, and the C daemon is unchanged.
2. **6b:** complete the missing `anyka-sdk` daemon surface (ISP controls and
   VI/VENC/OSD/audio adapters), implement all hardware command handlers and
   push/sound workers, add the `vendor-daemon` binary, logging, signals, and
   on-camera compatibility probes.
3. **6c:** deploy the Rust daemon in slot B, run the ONVIF/RTSP/FLV/audio/OSD/
   imaging A/B and the 24-hour soak, and remove unused SDK link dependencies.
   The C daemon remains the rollback and is not deleted in Phase 6.

Each slice gets its own design/plan update; the parent plan remains the
roadmap. This design and plan cover 6a only.

## Pinned C behavior

### Wire protocol and sockets

- Request: `[i32 cmd_id][u32 len][payload]`, little-endian.
- Response: `[i32 status][u32 len][payload]`, little-endian.
- Maximum request: 1 MiB; a larger length disconnects the daemon (crash-only).
- Statuses: `STATUS_OK=0`, `STATUS_ERROR=-1`, `VD_STATUS_STALE_EPOCH=-2`,
  `VD_STATUS_BUSY=-3`.
- Sockets: `/tmp/vd-ctrl.sock`, `/tmp/vd-frame-main.sock`,
  `/tmp/vd-frame-sub.sock`. Audio notifications ride the main socket because
  the consumer reads the stream id from the ring slot.
- Frame notification: 20 bytes, five little-endian `u32`s: `slot_index`,
  `frame_len`, `flags`, `stream_id`, `seq_no`. Flags: last fragment, socket
  fallback, frame dropped (bits 0..2).
- Socket creation unlinks a stale path, binds and listens with backlog 4; clean
  shutdown unlinks all three paths.

### Lifecycle and control-client rules

The C daemon promotes the first client that issues a lifecycle command to the
control client; other clients may send non-lifecycle commands and `HELLO`.
`VD_STATUS_ERROR` is returned for lifecycle commands from a non-control client,
and the request payload is still consumed so the stream stays in sync. Any
control-client disconnect, read error, or oversized request makes the process
exit (`_exit(1)` in C); frame-client disconnects do not.

C lifecycle commands, reproduced exactly: `VI_MATCH_SENSOR`, `VI_OPEN`,
`VI_CLOSE`, `VI_SET_CHANNEL_ATTR`, `VI_CAPTURE_ON`, `VI_CAPTURE_OFF`,
`VI_SET_FLIP_MIRROR`, `VPSS_INIT`, `VPSS_DESTROY`, `OSD_INIT`, `OSD_SET_RECT`,
`OSD_DRAW_STR`, `OSD_SET_ENABLE`, `OSD_SET_STYLE`, `VENC_SET_CFG_PATH`,
`VENC_OPEN`, `VENC_CLOSE`, `VENC_REQUEST_STREAM`, `VENC_CANCEL_STREAM`,
`AI_OPEN`, `AI_CLOSE`, `AENC_OPEN`, `AENC_CLOSE`, `AENC_SET_ATTR`,
`AUDIO_START_PUSH`, `AUDIO_STOP_PUSH`, `AUDIO_PLAY`, `CMD_SHUTDOWN`.
`HELLO` is exempt. `VENC_SET_RC`, `VENC_SET_IFRAME`, `VENC_START_PUSH`,
`VENC_STOP_PUSH`, `VI_GET_SENSOR_RESOLUTION`, AI volume setters, all ISP
commands, and error queries are non-lifecycle.

`CMD_HELLO` returns `[u32 epoch][u32 shm_version]` (version 4) and never needs
control ownership. `CMD_SHUTDOWN` is lifecycle: reply OK, then stop.

### Shared-memory ring

- Layout: 64-byte header, then 8 slots of 256 KiB (64-byte slot header +
  262,080-byte data area). Total mapping: 2,097,216 bytes.
- Header fields: `magic=0x56444653`, `version=4`, `total_size`, `slot_count=8`,
  `slot_data_size`, `write_seq`, `read_seq`, `flags`, `overflow_count`,
  `eviction_count`, `socket_fallback_count`, `dropped_count`, `epoch`, 12 bytes
  padding.
- Slot header fields: `state`, `frame_len`, `timestamp_ms`, `_ts_pad`, `seq_no`,
  `frame_type`, `stream_id`, `checksum`, `wall_clock_us`, two reserved words,
  16 bytes padding.
- Slot states: EMPTY=0, WRITING=1, READY=2, READING=3. Ring flags: SHUTDOWN=1,
  OVERFLOW=2. Frame types: P=0, I=1, B=2, Pi=3. Streams: main=0, sub=1,
  audio=2.
- `Ring::create` opens `/tmp/vendor-frame-ring.shm` (mode 0600) without
  truncating it, resizes it to the fixed total, maps it, zeroes the
  header/slots, and stamps a fresh non-zero epoch drawn from `/dev/urandom`
  (falling back to a PID/clock mix). Avoiding truncation keeps a client mapping
  the old inode from receiving SIGBUS during a daemon restart. Recreating over
  the same path must produce a different epoch. A live `Ring` holds an
  exclusive `flock` for its mapping lifetime; a second creator on the same
  path fails with `AlreadyOpen`.
- Write order: reject shutdown/too-large, check `write_seq - read_seq >= 8`
  (set OVERFLOW, return full), claim the destination EMPTY/READY -> WRITING
  with CAS (return full if a consumer leases it as READING), copy, barrier,
  fill slot fields, mark READY, increment `write_seq`. `wall_clock_us` is
  filled before READY (stricter than C's post-write fill). A full ring lets an
  I-frame evict the oldest READY P/Pi slot and advance `read_seq` by a relative
  increment; eviction scans the wrapping sequence distance. P/Pi overflow is
  dropped.
- `Ring::reset` clears sequences, flags, counters, and slot states while
  preserving magic/version/sizes/epoch. Callers must ensure consumers are
  quiescent; C's push-start path owns that coordination. `shutdown` sets the SHUTDOWN flag.
  Clean shutdown unmaps and unlinks the file; a crash leaves cleanup to the OS.

### Object tokens

Tokens are 32-bit values carried in a `u64` field: kind bits 3..0, slot index
bits 9..4, slot generation bits 15..10, low 16 bits of the daemon epoch bits
31..16. Kinds: none=0, VI=1, VENC=2, AI=3, AENC=4, STREAM=5. The table has 64
slots; generation increments on every allocation. Resolution validates kind,
full epoch low-16 match, live slot, stored slot kind, and slot generation in
that order. The stored-kind check is intentional hardening beyond C.

### Push timestamps and stream mapping

- Video: first frame anchors to 0. Subsequent frames track a 64-bit rollover
  epoch (a backward jump > half the 32-bit range adds 2^32), clamp candidates
  into `0..=u32::MAX`, and forward-clamp steps above 5,000 ms to the last sane
  interval (initial 66 ms, learned from 16..=1,000 ms, bounded 16..=250 ms).
  Non-positive steps advance by 1 ms. A signed correction keeps later frames
  continuous.
- Audio: subtract the main video stream's first timestamp; a backward jump
  > half the range adds a 2^32 epoch; below the anchor saturates to 0; values
  above `u32::MAX` clamp. Audio frames are dropped until video is anchored.
- Push slots are main=0, sub=1, audio=2; the ring stream id is the same value.

## 6a architecture

### Crate and boundaries

- New workspace member `cross-compile/vendor-daemon-rs`, package
  `vendor-daemon-rs`; 6a is a library only (no binary, no SD payload change).
- Runtime dependencies: `libc` and `thiserror` only; no `anyka-sdk` dependency
  and no vendor libraries in 6a.
- Modules: `protocol` (constants, command classification, framing, frame
  notification), `ring` (shared memory), `object` (token table), `push`
  (timestamp clocks and stream mapping), `server` (sockets/lifecycle/notifier),
  and a small `sys` module for `poll(2)`.
- `unsafe` is confined to `ring` (mmap/atomic access to shared memory) and
  `sys` (poll), with `// SAFETY:` comments. All public APIs are safe Rust.

### Server core

```rust
pub struct ServerConfig {
    pub ctrl_path: PathBuf,
    pub frame_main_path: PathBuf,
    pub frame_sub_path: PathBuf,
    pub ring_path: PathBuf,
}
impl Default for ServerConfig { /* C socket/ring paths */ }

pub struct Server;
impl Server {
    pub fn bind(config: ServerConfig) -> Result<Self, ServerError>;
    pub fn context(&self) -> CommandContext;
    pub fn run<H: CommandHandler>(self, handler: H) -> ServerExit;
}

#[derive(Clone)]
pub struct CommandContext {
    pub ring: Arc<Mutex<Ring>>,
    pub frames: FrameNotifier,
}

pub trait CommandHandler {
    fn handle(&mut self, ctx: &CommandContext, command: i32, payload: &[u8]) -> CommandOutcome;
}
pub enum CommandOutcome {
    Reply { status: i32, payload: Vec<u8> },
    Crash,
}
pub enum ServerExit { CleanShutdown, Crash }
```

- `bind` creates the ring and the three listeners, so tests can connect before
  `run`; the ring epoch is fixed at bind.
- `HELLO` and `SHUTDOWN` are handled by the core, as are the VPSS no-ops
  (`VPSS_INIT`/`VPSS_DESTROY` reply `STATUS_OK`) and reserved VENC pull commands
  (`VENC_GET_STREAM`/`VENC_RELEASE_STREAM` reply `STATUS_ERROR`). All other
  known commands are passed to the handler after control-client enforcement.
  Unknown commands get `STATUS_ERROR` without calling the handler.
- The handler owns its object table (with whatever hardware/backend object type
  it needs) so the core does not depend on handler representation. 6b creates
  it from `server.context().ring` epoch.
- A successful `SHUTDOWN` sends OK, sets the ring SHUTDOWN flag, unlinks the
  sockets, and returns `CleanShutdown`. Any control-client EOF/read error,
  oversized request, or handler `Crash` returns `Crash`. Frame-client EOF only
  clears that notification channel.
- The 6b binary will map `Crash` to immediate process exit; the 6a library
  returns it so host tests can assert the event loop stopped.
- `MAX_CLIENTS` limits control and frame clients together, matching C's shared
  `fds[]` cap. `FrameNotifier` accepts at most one frame client per main/sub
  socket, rejects extras, and writes the 20-byte notification on the matching
  channel; audio stream notifications use the main channel. No client is a
  successful no-op. Notification writes are non-blocking: a full buffer,
  partial write, or dead peer closes that frame channel immediately.
- A control request must complete (header and payload) within a 1 s absolute
  deadline; a stalled partial request returns `Crash`, turning C's indefinite
  block into the crash-only recovery path. Connected frame sockets are polled
  for HUP/ERR only, so notification data cannot make `poll` spin.
- Ring creation failure is fatal for the server (the C daemon continues
  socket-only, but the modern client rejects a zero epoch; failing early is
  simpler and safer).

### Deferred to 6b

- `src/main.rs`, logging setup/redirection and `VENDOR_DAEMON_*` environment
  handling, signal handling, and heartbeat.
- All hardware command payloads/handlers.
- Push worker threads, no-data exit, heartbeat, sound parsing/worker, and the
  full I-frame/P-frame overflow notification policy (6a provides the ring
  primitives and clock state machines).
- Missing anyka-sdk daemon APIs and VI/VENC/OSD ownership adjustments.
- On-camera validation and A/B cutover.

## Validation

6a has no hardware or deployment change, so there is no camera gate. Host
tests cover:

- protocol constants/frame notification encoding and command classification;
- request/response framing, HELLO/SHUTDOWN, control-client promotion and
  rejection, core VPSS/reserved replies, MAX_CLIENTS, oversized-request crash,
  control-client EOF crash, frame-client EOF survival, and 20-byte
  notifications on main/sub (audio via main);
- ring layout matches the onvif-rust constants, fresh/recreated epochs, write
  ordering, overflow, I-frame eviction of P/Pi, reset, shutdown, and clean
  unlink;
- object token/epoch/slot-generation/kind validation and slot reuse;
- video/audio timestamp normalization and stream mapping (including the C
  `test_push_slots` expectations);
- ARM library build with the vendored toolchain; no vendor libraries linked.

The existing 63 `onvif-rust` IPC tests and C daemon host tests are the
compatibility oracle; 6a reproduces their pinned constants and adds server
integration tests against a fake handler backend.

## Implementation outcome

Implemented on 2027-01-02 on branch `feat/vendor-daemon-rs` (base `4bb719ee`).
Code commits: `682a928a` (protocol), `bebf97af` (ring), `32135e27` (objects),
`12a224fd` (push clocks), `3d45747f` (server), parent fixes `796bc094`,
Claude-review fixes `c52e8341`, bot-review fixes `d37fb8e6`, and Copilot-review
fixes `e0434a48`, plus the generation-wrap test commit `f16b7588`. Docs:
`ba9ed44c` (plan), `3d281f67` (approval), and this outcome update.

Host validation at `f16b7588`: 71 `vendor-daemon-rs` tests pass, the merged
`anyka-sdk` baseline is 262 passing, `fmt --check`, clippy
`--all-targets -D warnings`, rustdoc `-D warnings`, and the ARM release library
build all pass. Server tests passed 10 consecutive runs. No binary, SDK
dependency, hardware path, or deployment change was added, so 6a has no camera
gate.

### Delivered

- `protocol`: all command ids, lifecycle/known classification, little-endian
  request/response framing, 20-byte frame notifications, status/socket constants.
- `ring`: 64-byte header + 8 x 256 KiB slots, fresh `/dev/urandom` epoch,
  exclusive `flock` ownership, no-truncate restart sizing, low-bit-mixed
  fallback epoch, atomic shared fields (state, sequences, flags, counters),
  volatile slot metadata, lease-safe destination claim, wrapping-distance CAS
  P/Pi eviction with a relative `read_seq` advance, reset, shutdown,
  unlink-on-drop, and `Ring::leak` for a future wedged-worker exit.
- `object`: 64-slot token table with kind, epoch low-16, live-slot, stored-kind,
  and generation validation; generation bumps on every allocation.
- `push`: video/audio timestamp normalization and stream mapping, including the
  C `test_push_slots` expectations.
- `server`/`sys`: three listeners with backlog 4, poll loop, control-client
  lifecycle, combined `MAX_CLIENTS`, core replies for HELLO/SHUTDOWN/VPSS and
  reserved VENC commands, listener-owned socket cleanup, frame-channel close
  during cleanup, non-blocking notification writes that close a stalled or
  partial peer, HUP/ERR-only frame polling, a 1 s control-request deadline, and
  bounded host tests.

### Deviations and decisions

- Ring structs use `#[repr(C)]` rather than packed attributes; field offsets
  and sizes are identical to C and individually test-pinned.
- The C video clock underflows its unsigned anchor subtraction when the raw
  timestamp jumps backward before a wrap, so that case saturates and takes the
  forward clamp (+ the current sane interval) rather than the 1 ms backward
  branch. Rust matches C and pins the `500 -> 499 -> 67` case. The 1 ms branch
  applies to equal timestamps or candidates that are at/below the last output
  without the unsigned underflow.
- C's eviction advances `read_seq` by one relative to the live value (not to
  the evicted slot index) and may skip an earlier I/B frame; Rust matches and
  tests this behavior.
- Rust validates the live slot's stored kind in addition to the token kind.
- `wall_clock_us` is stamped before READY; C stamps it after the slot is
  visible. Rust's order is intentionally stricter.
- 6a cleans up sockets and the ring on both exit paths so host tests are
  deterministic and no worker threads exist. C's crash path uses `_exit` and
  leaves cleanup to the OS. 6b must decide whether to preserve true crash-only
  cleanup and use `Ring::leak` for a wedged worker.
- `sys::unix_listener` uses a small libc wrapper to preserve the C backlog of 4;
  the unsafe boundary stays confined to `ring` and `sys`.
- `Ring::leak` is implemented with a `cleanup_on_drop` flag rather than
  `mem::forget`, so the intentional skip is explicit and analyser-clean.
- A control request must complete within a 1 s absolute deadline, and frame
  notification writes are non-blocking with immediate channel close on
  partial/full/dead writes. Both are deliberate hardening beyond C; a stalled
  control client becomes `Crash`, and a stalled frame client is dropped.
- `Ring::reset` retains C's contract: it is only safe while consumers are
  quiescent. The protocol has no cross-process reader lock, so the caller (6b
  push-start) must not reset while leases or new frames are in flight.

### Remaining for 6b/6c

Hardware handlers and missing SDK surface, push/sound workers, the daemon
binary with logging/signals/heartbeat, on-camera probes, slot-B A/B cutover,
and 24-hour soak. The implementation plan remains in the repository until
explicit permission to delete it is granted.
