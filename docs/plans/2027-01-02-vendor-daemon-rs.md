# Rust vendor-daemon core (Phase 6a) Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Add the hardware-independent core of `cross-compile/vendor-daemon-rs` — protocol framing and constants, shared-memory ring, object tokens, push clocks, and the socket/lifecycle server — with host tests.

**Architecture:** A new library-only workspace crate. `protocol` pins the existing wire protocol and command classification; `ring` safely maps and writes the 2 MiB shared-memory ring; `object` implements the 32-bit token table; `push` ports the video/audio timestamp algorithms; `server` owns three Unix sockets and a poll loop, handing known commands to a `CommandHandler` while enforcing C lifecycle rules. No hardware or SDK code is in this slice.

**Tech Stack:** Rust 2024, `libc` (mmap/poll), `thiserror`, std Unix sockets/threads. No `anyka-sdk` dependency, no vendor libraries, no new external crates.

**Spec:** [2027-01-02-vendor-daemon-rs-design.md](2027-01-02-vendor-daemon-rs-design.md)

## Global Constraints

- Worktree: `/home/kmk/dev/anyka-dev/.worktrees/vendor-daemon-rs`; branch `feat/vendor-daemon-rs`; base `origin/main` at `4bb719ee`. Never touch the main checkout or the C daemon/SD payload.
- Execute Tasks 1-5 only. Stop before Task 6 (parent-run gates, Claude review, PR, closeout). Do not touch the camera.
- From the worktree root: `source ./setenv.sh`, then `cd cross-compile/onvif-rust` for every cargo command. Host target `x86_64-unknown-linux-gnu`; ARM target `armv5te-unknown-linux-uclibceabi`. Baseline merged `anyka-sdk` suite (262 tests) passes before changes.
- One commit per task with the message shown. Do not push, open a PR, create worktrees, delete/overwrite unrelated files, or run destructive commands. Do not leave the worktree dirty.
- `unsafe` is permitted only in `vendor-daemon-rs/src/ring.rs` and `vendor-daemon-rs/src/sys.rs`, each block carrying a `// SAFETY:` comment. No `unwrap`/`expect` in production paths. Public items have rustdoc; run `RUSTDOCFLAGS='-D warnings' $CARGO doc ... --no-deps`.
- No new dependency beyond `libc` and `thiserror` (both already used by `anyka-sdk`). No binary target and no SD/payload/Makefile changes in 6a. The C daemon stays production.
- Keep exact public names/signatures below. Report deviations, commit ids, test counts, and gate results; the parent independently verifies.

## Review Focus

1. Wire and ring compatibility: request/response framing, all command IDs/statuses, frame-notification 20-byte layout, ring header/slot sizes and offsets, epoch freshness, and SHUTDOWN/cleanup behavior must match the C daemon and `onvif-rust` client.
2. Lifecycle/access control: only the first lifecycle client becomes control; rejected lifecycle payloads are consumed; HELLO is exempt; control-client EOF/read errors/oversized requests end the server as Crash; frame-client disconnects do not.
3. Ring ordering/concurrency: WRITING->READY publication, overflow detection, P/Pi eviction during I-frame pressure, reset/epoch preservation, and clean unlink on drop; no stale data from a previous generation.
4. Token safety: kind, truncated epoch, slot, and generation all validated; generation bumps on every reuse; tokens with upper 32 bits set follow the C truncation rule; table-full and free-slot behavior.
5. Timestamp edge cases: first-frame anchor, 32-bit rollover, forward clamp and sane-interval bounds, backward/duplicate monotonic advance, audio-before-video-anchor behavior, and clamp saturation.

---

### Task 1: Crate scaffold and protocol module

**Files:**
- Modify: `cross-compile/Cargo.toml` (add `"vendor-daemon-rs"` to workspace members)
- Create: `cross-compile/vendor-daemon-rs/Cargo.toml`
- Create: `cross-compile/vendor-daemon-rs/src/lib.rs`
- Create: `cross-compile/vendor-daemon-rs/src/protocol.rs`
- Create: `cross-compile/vendor-daemon-rs/src/protocol/tests.rs`

**Interfaces:**
- Package `vendor-daemon-rs`, edition 2024, library only; dependencies `libc = "0.2"`, `thiserror = "2.0"`. `src/lib.rs` declares `pub mod protocol;` plus the modules added by later tasks.
- In `protocol`: C socket paths, `MAX_REQUEST_SIZE = 1_048_576`, `MAX_CLIENTS = 4`, status constants (`STATUS_OK`, `STATUS_ERROR`, `VD_STATUS_STALE_EPOCH`, `VD_STATUS_BUSY`), and every command ID from the C `protocol.h` (including reserved VENC get/release, unused gaps kept only as comments).
- `pub fn is_lifecycle_command(command: i32) -> bool` and `pub fn is_known_command(command: i32) -> bool`, matching the design's exact list. `HELLO` is known and not lifecycle; `SHUTDOWN` is lifecycle.
- `pub fn encode_request_header(command: i32, length: u32) -> [u8; 8]`, `pub fn decode_request_header(bytes: &[u8; 8]) -> (i32, u32)`, `pub fn encode_response(status: i32, payload: &[u8]) -> Vec<u8>`, and `pub fn decode_response_header(bytes: &[u8; 8]) -> (i32, u32)` using little-endian fields.
- `pub struct FrameNotification { pub slot_index: u32, pub frame_len: u32, pub flags: u32, pub stream_id: u32, pub seq_no: u32 }` with `to_le_bytes(&self) -> [u8; 20]` and `from_le_bytes(&[u8; 20]) -> Self`; flag constants and stream ID constants (MAIN/SUB/AUDIO).
- Tests pin command values for every defined ID, status values, known/lifecycle classification (including the non-lifecycle streaming/ISP/error commands), exact header/frame-notification bytes, and response encoding.

**Steps:**
- [ ] Write the protocol tests first, add the scaffold, run `$CARGO test --target x86_64-unknown-linux-gnu -p vendor-daemon-rs protocol`.
- [ ] Add the protocol module/constants/framing; rerun tests; run `$CARGO fmt -p vendor-daemon-rs --check` and clippy.
- [ ] Commit as `feat(vendor-daemon-rs): add protocol constants and framing`.

### Task 2: Shared-memory ring

**Files:**
- Create: `cross-compile/vendor-daemon-rs/src/ring.rs`
- Create: `cross-compile/vendor-daemon-rs/src/ring/tests.rs`

**Interfaces:**
- Constants from `vd_ring_buffer.h`: `VD_SHM_PATH`, `VD_SHM_MAGIC=0x5644_4653`, `VD_SHM_VERSION=4`, `VD_SHM_SLOT_COUNT=8`, `VD_SHM_SLOT_SIZE=262_144`, `VD_SHM_HEADER_SIZE=64`, `VD_SHM_SLOT_HDR_SIZE=64`, `VD_SHM_SLOT_DATA_SIZE=262_080`, `VD_SHM_TOTAL_SIZE=2_097_216`; slot states, ring flags, stream IDs, frame types.
- `#[repr(C)] pub struct RingHeader` and `SlotHeader` with the exact field order/padding from the design (both 64 bytes); `pub struct RingFrame<'a> { pub data: &'a [u8], pub timestamp_ms: u32, pub seq_no: u32, pub frame_type: u32, pub stream_id: u32 }`.
- `pub enum RingWriteError { Full, TooLarge, Shutdown }` and `pub enum RingError { Io(#[from] io::Error), ... }`. `pub struct Ring`; methods: `pub fn create(path: &Path) -> Result<Self, RingError>`, `pub fn epoch(&self) -> u32`, `pub fn header(&self) -> RingHeader`, `pub fn slot(&self, index: usize) -> Option<SlotHeader>`, `pub fn write(&mut self, frame: &RingFrame<'_>) -> Result<usize, RingWriteError>`, `pub fn evict_oldest_pframe(&mut self) -> Option<usize>`, `pub fn reset(&mut self)`, `pub fn shutdown(&mut self)`, `pub fn is_shutdown(&self) -> bool`.
- `Ring::create` uses `/dev/urandom` for a non-zero epoch with a PID/clock fallback, opens/creates/truncates the path, maps it, initializes the header/slots, and stamps the epoch. `write` follows the C order (shutdown/too-large checks, full check plus OVERFLOW flag, WRITING, copy, barrier, fields, READY, increment `write_seq`) and sets `wall_clock_us` from `CLOCK_MONOTONIC` before READY. `evict_oldest_pframe` evicts the first READY P/Pi slot in `[read_seq, write_seq)`, sets it EMPTY, advances `read_seq`, and returns its index.
- `reset` clears sequences/flags/counters/slot states but preserves magic/version/sizes/epoch; `shutdown` sets the SHUTDOWN flag; `Drop` unmaps and unlinks the path (one Ring per path per process; tests may create a fresh path after dropping). `unsafe impl Send for Ring` is allowed with a SAFETY note; no `Sync`.
- Tests: layout/size/offset constants and onvif-rust magic/version/count/data-size values; fresh non-zero epoch and a different epoch after dropping/recreating on the same path; write/slot readback and ordering; too-large/shutdown/full errors; eviction skips I/B slots, prefers oldest P/Pi, advances read_seq; reset preserves epoch/geometry; shutdown then write refusal; drop unlinks the ring file (use unique temp paths).

**Steps:**
- [ ] Write failing ring tests, implement `ring.rs`, run `$CARGO test --target x86_64-unknown-linux-gnu -p vendor-daemon-rs ring`.
- [ ] Run the full crate tests and clippy; commit as `feat(vendor-daemon-rs): add shared-memory frame ring`.

### Task 3: Object token table

**Files:**
- Create: `cross-compile/vendor-daemon-rs/src/object.rs`
- Create: `cross-compile/vendor-daemon-rs/src/object/tests.rs`

**Interfaces:**
- `#[repr(u8)] pub enum ObjectKind { Vi=1, Venc=2, Ai=3, Aenc=4, Stream=5 }`; `pub struct ObjectTable<T>` with `pub fn new(epoch: u32) -> Self`.
- Token layout constants and helpers per the design: kind bits 3..0, slot bits 9..4, generation bits 15..10, epoch bits 31..16. `register(&mut self, kind: ObjectKind, value: T) -> Result<u64, ObjectError>` returns a token with upper 32 bits zero. `resolve(&mut self, token: u64, expected: ObjectKind) -> Result<&mut T, ObjectError>` truncates to `u32`, validates kind, epoch, live slot, and generation. `unregister(&mut self, token: u64, expected: ObjectKind) -> Option<T>` removes and returns a matching live value (kind/epoch/slot/generation validated); stale or mismatched tokens are ignored.
- 64 slots, first-free allocation, generation bumped on every allocation (stored as `u16`, token uses its low 6 bits), epoch stored as low 16 bits. `ObjectError` should distinguish at least `Full`, `KindMismatch`, `StaleEpoch`, `InvalidSlot`, `SlotFree`, and `StaleGeneration`.
- Tests: token field packing; successful resolve; each validation failure (wrong kind, stale epoch, free/invalid slot, wrong generation); high 32 bits ignored; table full at 64; unregister frees and next register reuses first free slot with a bumped generation; re-registering a stale token fails; epoch truncation; `ObjectKind` numeric values.

**Steps:**
- [ ] Write failing tests, implement the table, run `$CARGO test --target x86_64-unknown-linux-gnu -p vendor-daemon-rs object`.
- [ ] Full crate tests and clippy; commit as `feat(vendor-daemon-rs): add object token table`.

### Task 4: Push clocks and stream mapping

**Files:**
- Create: `cross-compile/vendor-daemon-rs/src/push.rs`
- Create: `cross-compile/vendor-daemon-rs/src/push/tests.rs`

**Interfaces:**
- `pub fn slot_index(stream_id: u32) -> Option<usize>` (main 0, sub 1, audio 2, else None) and `pub fn ring_stream_id(stream_id: u32) -> u32` (main/sub/audio preserved; unknown maps to main as in C).
- `pub struct VideoClock` with `pub fn new() -> Self` and `pub fn normalize(&mut self, raw_timestamp_ms: u32) -> u32`; exact C video rule from the design (`TS_MAX_FORWARD_MS=5000`, sane interval bounds 16..=1000, initial sane interval 66, forward clamp step `last_sane.clamp(16, 250)`, backward/duplicate step 1, correction, 0..=u32::MAX saturation, 2^32 rollover epoch, first frame returns 0). Add `pub fn first_timestamp_ms(&self) -> Option<u32>` for the audio anchor.
- `pub struct AudioClock` with `pub fn new() -> Self` and `pub fn normalize(&mut self, raw_timestamp_ms: u32, first_video_ms: u32) -> u32`; exact C rule (rollover epoch from backward half-range jumps, saturate below anchor to 0, clamp above `u32::MAX`).
- Tests: stream mapping; audio cases from C `test_push_slots.c` (5000/1000 -> 4000; below anchor -> 0; rollover -> `2^32 + 200 - 1000`); video first frame anchors and returns 0; normal interval learning; forward clamp above 5000 (initial 66, bounded step, later learned interval, correction continuity); backward/equal timestamps advance by 1; rollover; saturation; frames after a clamp stay monotonic.

**Steps:**
- [ ] Write failing tests from the C cases and the listed edge cases; implement; run `$CARGO test --target x86_64-unknown-linux-gnu -p vendor-daemon-rs push`.
- [ ] Full crate tests and clippy; commit as `feat(vendor-daemon-rs): port push timestamp clocks`.

### Task 5: Socket/lifecycle server and frame notifications

**Files:**
- Create: `cross-compile/vendor-daemon-rs/src/server.rs`
- Create: `cross-compile/vendor-daemon-rs/src/server/tests.rs`
- Create: `cross-compile/vendor-daemon-rs/src/sys.rs` (safe `poll(2)` wrapper; only unsafe module outside ring)

**Interfaces:**
- `pub struct ServerConfig { pub ctrl_path: PathBuf, pub frame_main_path: PathBuf, pub frame_sub_path: PathBuf, pub ring_path: PathBuf }` with `Default` using the C paths; `pub enum ServerError` (I/O and ring errors); `pub struct Server` with `pub fn bind(config: ServerConfig) -> Result<Self, ServerError>`, `pub fn context(&self) -> CommandContext`, and `pub fn run<H: CommandHandler>(self, handler: H) -> ServerExit`.
- `#[derive(Clone)] pub struct CommandContext { pub ring: Arc<Mutex<Ring>>, pub frames: FrameNotifier }`; `pub trait CommandHandler { fn handle(&mut self, ctx: &CommandContext, command: i32, payload: &[u8]) -> CommandOutcome; }`; `pub enum CommandOutcome { Reply { status: i32, payload: Vec<u8> }, Crash }`; `pub enum ServerExit { CleanShutdown, Crash }`.
- `pub struct FrameNotifier` (Clone) with `pub fn notify(&self, stream_id: u32, notification: &FrameNotification) -> io::Result<()>`; one client per frame socket, extra connections closed, audio stream notifications use the main channel, no client is `Ok(())`, write failure is returned to the caller and cleared on the next poll HUP.
- `Server::bind` creates the ring and three listeners (unlink stale socket paths first, backlog 4), exposing the bound sockets before `run` so tests can connect. `run` uses poll on control/frame listeners, control clients, and frame clients. Core handles `HELLO` (`[epoch][version]`, no control needed) and `SHUTDOWN` (lifecycle; reply OK, set ring SHUTDOWN, unlink sockets, return CleanShutdown). For other known commands it enforces the lifecycle/control rule, consumes payload even on rejection, then calls the handler and sends `CommandOutcome::Reply` or returns Crash on `CommandOutcome::Crash`. Unknown commands get `STATUS_ERROR` without calling the handler. A control-client EOF/read error, oversized request, poll/accept/response I/O failure, or handler Crash returns Crash; a frame-client EOF only clears that frame channel. Cleanup closes/unlinks sockets and lets the ring drop; clean shutdown also sets the ring flag.
- `Server::bind` ring failure is fatal (`Err`), unlike the C socket-only fallback. No signal handling or logging in 6a. `sys.rs` wraps `libc::poll` safely with a `// SAFETY:` comment; no other unsafe outside `ring.rs`/`sys.rs`.
- Tests (temp socket/ring paths, unique per test; fake `CommandHandler`): HELLO returns epoch/version; first lifecycle command promotes its client, a second client's lifecycle command gets STATUS_ERROR and its payload is consumed while the connection remains usable; non-lifecycle commands are allowed from the second client; unknown command returns error without handler call; oversized request returns Crash; control-client disconnect returns Crash; frame-client disconnect leaves the server running; second frame client is rejected; handler Crash returns Crash; `SHUTDOWN` from a non-control client is rejected, from control sends OK and returns CleanShutdown with ring SHUTDOWN flag set and socket paths unlinked; frame notification delivery is 20 bytes on main/sub and audio rides main, with no-client no-op.

**Steps:**
- [ ] Write server tests first; implement `sys.rs`/`server.rs`; run `$CARGO test --target x86_64-unknown-linux-gnu -p vendor-daemon-rs server`.
- [ ] Full crate tests, clippy, fmt; commit as `feat(vendor-daemon-rs): add lifecycle server and frame notifications`.

### Task 6: Parent-run verification and closeout (do not execute as implementation subagent)

- [ ] Parent reruns `source ./setenv.sh`, `cd cross-compile/onvif-rust`, `$CARGO fmt -p vendor-daemon-rs --check`, `$CARGO test --target x86_64-unknown-linux-gnu -p vendor-daemon-rs`, clippy `--all-targets -- -D warnings`, rustdoc `-D warnings`, and the ARM release lib build; confirms no vendor libraries are linked and the C daemon/SD payload are unchanged.
- [ ] Parent verifies the wire/ring constants and server semantics against `vendor-daemon/src/*` and `onvif-rust/src/hal/anyka/ipc/*`, then runs the workflow's Claude Code review, PR, reviewer loop, and design outcome. **No camera gate for 6a**: this slice has no hardware path or deployed binary; camera validation starts in 6b.
