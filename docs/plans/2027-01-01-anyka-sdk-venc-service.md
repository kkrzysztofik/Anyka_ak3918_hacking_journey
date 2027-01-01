# Anyka SDK VENC Capture/Encode Service Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.
>
> **Status: all six tasks implemented, reviewed, and hardware-validated (2027-01-02).** Task 4's commit subject is `feat(anyka-sdk): wire VENC workers to encoder thread settings`; the real adapters landed in Task 2. This plan is retained only because repository rule 1 requires explicit written permission before deleting a file.

**Goal:** Connect the validated VI capture session to the Hantro H.264 backend through a bounded, zero-copy capture/encode service and validate both channels on the camera.

**Architecture:** One `VencService` owns a capture worker (moving the `Vi` into a `FrameSource`) and one encode worker (owning the `HantroDevice`, sessions, and output ION buffers). A leased `ViFrame` is cloned into bounded per-encoder input queues and released only after all encoder copies are dropped. Encoded bytes are copied once into owned `EncodedFrame` values delivered through bounded per-stream output queues. Host tests use fake source/backend traits; the real adapters sit behind `VencService::start`.

**Tech Stack:** Rust 2024, `std::thread` and condition variables, existing `libc`/`thiserror` dependencies, existing `Vi`, `IonPool`, `HantroDevice`, and `H264Encoder`.

**Spec:** `docs/plans/2027-01-01-anyka-sdk-venc-service-design.md`

## Global Constraints

- Target is `armv5te-unknown-linux-uclibceabi`; host checks use `--target x86_64-unknown-linux-gnu` with the vendored toolchain.
- Runtime dependencies stay `libc` and `thiserror`; do not add crates.
- All hardware access and unsafe stays behind `sys` and existing wrappers; no new vendor-library linking.
- No `unwrap()`/`expect()` in production code, public APIs have rustdoc, and every unsafe block has a `SAFETY:` reason.
- Keep input/output queues bounded; no unbounded hot-path queue.
- Use the vendor encoder service thread settings: 200 KiB stack and best-effort SCHED_RR priority 90.
- Files deleted only with explicit user permission; the design/plan retirement rule still requires permission for deleting the plan file.

## Review Focus

- A frame lease must remain alive until the last encoder finishes, including while an encoder is blocked in hardware encode or its input queue is full.
- Stop must not call `capture_off` until both workers have dropped all `ViFrame` leases, and must still complete when an output queue is full or a worker has failed.
- Input/output queue policies must be observable and deterministic: input overflow drops and counts new frames; output fullness applies backpressure without corrupting order.
- Configuration mismatches between an encoder and the selected VI slice must fail visibly rather than programming the core with the wrong byte count or address.
- A rejected `reconfigure` must leave the stream running with the prior settings, while fatal capture/encode failures must reach every consumer and survive until `stop`.

## Task 1: Add the zero-copy VI/Hantro input bridge

**Files:**
- Modify: `cross-compile/anyka-sdk/src/vi/frame.rs`
- Modify: `cross-compile/anyka-sdk/src/vi/tests.rs`
- Modify: `cross-compile/anyka-sdk/src/venc/hantro.rs`
- Add: `cross-compile/anyka-sdk/src/venc/hantro/tests.rs`

**Interfaces:**
- `ViFrame::phys_at(&self, offset: usize) -> Option<u32>` (`pub(crate)`): physical address of a byte offset inside the leased slot.
- `HantroInput` (`pub(crate)`): `new(phys, len) -> Option<Self>`, `len(&self) -> usize`.
- `HantroSession::input_bytes(&self) -> usize` (public getter, rustdoc).
- `HantroDevice::encode_input(&mut self, session, input: HantroInput, output, timeout)` (`pub(crate)`), with `encode(&IonBuffer, ...)` delegating to it.

- [ ] Add `test_vi_frame_physical_addresses_follow_main_sub_offsets` in `vi/tests.rs`: capture a frame, assert `phys_at(0)` is nonzero, `phys_at(main_len)` is the sub base and differs from main, `phys_at(usize::MAX)` is `None`.
- [ ] Run `$CARGO test --target x86_64-unknown-linux-gnu -p anyka-sdk vi::tests::test_vi_frame_physical_addresses_follow_main_sub_offsets` and confirm it fails because `phys_at` does not exist.
- [ ] Implement `phys_at` with `u32::try_from(offset).ok()?` and `checked_add` on `buffer.phys()`.
- [ ] Add `test_hantro_input_requires_address_and_length` in `venc/hantro/tests.rs`; declare `#[cfg(test)] mod tests;` in `hantro.rs`.
- [ ] Run that test and confirm it fails because `HantroInput` does not exist.
- [ ] Add `HantroInput`, `HantroDevice::encode_input`, refactor `encode` to call it, add `HantroSession::input_bytes`, and add `#[allow(dead_code)]` only if a helper is currently unused (remove once Task 4 uses it).
- [ ] Run the two tests, then `$CARGO test --target x86_64-unknown-linux-gnu -p anyka-sdk`, `$CARGO clippy --target x86_64-unknown-linux-gnu -p anyka-sdk --all-targets -- -D warnings`, and `$CARGO fmt -p anyka-sdk --check`.
- [ ] Commit with `feat(anyka-sdk): add zero-copy VI input bridge for Hantro`.

## Task 2: Implement the VENC service core and fake-driven pipeline

**Files:**
- Add: `cross-compile/anyka-sdk/src/venc/service.rs`
- Add: `cross-compile/anyka-sdk/src/venc/service/tests.rs`
- Modify: `cross-compile/anyka-sdk/src/venc/mod.rs`

**Interfaces:**
- Public: `VideoChannel`, `EncoderId`, `EncoderSpec`, `EncodedFrame` (accessors `data`, `into_data`, `timestamp_ms`, `sequence`, `is_intra`, `channel`), `VencError`, `VencService`, `VencStream` as fixed in the design.
- Internal traits: `FrameSource { start, next_frame(timeout), stop }`, `EncodeBackend { create_session(spec) -> input_bytes, encode_frame(session, HantroInput, timeout) -> EncodedPayload, request_intra, reconfigure }`.
- Internal `SourceFrame` carrying timestamp, sequence, main/sub physical addresses and lengths, plus an `Arc<dyn Any + Send + Sync>` lease guard; cloning the `SourceFrame` clones the guard.
- Test-only constructor `VencService::start_with_parts(source, backend, specs)`.
- `EncodedPayload { data: Vec<u8>, intra: bool }` from the backend.

- [ ] Add failing tests to `venc/service/tests.rs` for: empty specs rejected; main and sub streams both encode one frame with correct `HantroInput` addresses/lengths and metadata; source starts exactly once; stop closes capture exactly once; `VencStream` data/metadata accessors; `VencStream: Send + Sync` and required `VencService` thread-safety.
- [ ] Run the tests and confirm they fail because the service types do not exist.
- [ ] Implement the public types, error mapping, `SourceFrame`, bounded input and output queues (input cap 2, output cap 4), shared shutdown/fatal state, capture worker, basic encode worker, start/stop, and `Drop`.
- [ ] Implement fake `FrameSource`/`EncodeBackend` test helpers using channels/gates so tests are deterministic and never rely on raw sleeps.
- [ ] Run the service tests, then the package gates (test, clippy, fmt).
- [ ] Commit with `feat(anyka-sdk): add VENC capture and encode service`.

## Task 3: Add controls, backpressure, drop accounting, and error paths

**Files:**
- Modify: `cross-compile/anyka-sdk/src/venc/service.rs`
- Modify: `cross-compile/anyka-sdk/src/venc/service/tests.rs`

**Interfaces:**
- `VencStream::request_intra`, `reconfigure` (synchronous reply via a one-shot channel), `recv_timeout`, `try_recv`, `dropped_frames`.
- `ControlMessage::{RequestIntra, Reconfigure}` processed by the encode worker before selecting the next input frame.

- [ ] Add failing tests for: `request_intra` marks the next encoded frame intra; `reconfigure` applies before the next frame and returns backend errors without stopping the stream; rejected reconfigure leaves old settings; a full input queue drops newest frames and increments `dropped_frames`; output backpressure blocks the encoder and resumes when consumed; a fatal backend error reaches every stream as `WorkerFailed` and is returned by `stop`; stop is idempotent and `Drop` stops workers.
- [ ] Run the tests and confirm they fail for the missing control/backpressure/error behavior.
- [ ] Implement the control queue, synchronous reconfigure replies, input drop accounting, output-space waiting, fatal error recording, and shutdown queue cleanup.
- [ ] Ensure controls/recv after stop return `StreamClosed` and that a failed reconfigure does not set the service fatal state.
- [ ] Run the package gates; commit with `fix(anyka-sdk): harden VENC service controls and backpressure` (wording may be `feat` if enforced as one feature).

## Task 4: Wire the real VI source, Hantro backend, and worker thread settings

**Files:**
- Add: `cross-compile/anyka-sdk/src/sys/thread.rs`
- Add: `cross-compile/anyka-sdk/src/sys/thread/tests.rs`
- Modify: `cross-compile/anyka-sdk/src/sys/mod.rs`
- Modify: `cross-compile/anyka-sdk/src/venc/service.rs`
- Modify: `cross-compile/anyka-sdk/src/vi/frame.rs` (if the physical helper needs any final adjustment)
- Modify: `cross-compile/anyka-sdk/src/venc/hantro.rs` (only if a public helper is needed by the real backend)

**Interfaces:**
- `sys::thread::{ENCODER_STACK_SIZE, ENCODER_PRIORITY, spawn_worker, set_current_priority}` (`pub(crate)`).
- `ViSource` implementing `FrameSource` over `Vi` (`start = capture_on`, `next_frame = get_frame` mapping timeout to `Ok(None)`, `stop = capture_off`).
- `HantroBackend` implementing `EncodeBackend` with `HantroDevice`, one `HantroSession` and one output `IonBuffer` per session; output buffer size matches the existing `venc_probe` formula.
- Public `VencService::start(vi, pool, specs)` now builds `ViSource`/`HantroBackend` and spawns workers with 200 KiB stacks and best-effort priority 90.

- [ ] Add a failing `sys::thread` test that `spawn_worker("test-worker", || 42)` returns a joined value even when realtime priority is unavailable.
- [ ] Implement `sys::thread` with a `std::thread::Builder` stack size, thread name, and a best-effort `libc::pthread_setschedparam(SCHED_RR, priority)` helper in the `sys` layer; run the test.
- [ ] Add host-testable tests for real-path error ordering: `VencService::start` rejects empty specs before opening hardware; optionally test invalid specs if validation can occur before device startup.
- [ ] Implement `ViSource`, `HantroBackend`, `HantroBackend` session/output allocation, and public `VencService::start`/`stop` using the real adapters.
- [ ] Add compile-time `Send`/`Sync` assertions for the service/stream types and any real worker payloads that can be checked on host.
- [ ] Run package gates and the ARM release build of the SDK; commit with `feat(anyka-sdk): wire VENC service to VI and Hantro`.

## Task 5: Validate the service on the camera through an extended `venc_probe`

**Files:**
- Modify: `cross-compile/anyka-sdk/examples/venc_probe.rs`
- Possibly modify: `docs/reference/anyka-codec-deep-dive.md` if the probe usage/evidence belongs there

**Interfaces:**
- Preserve the existing synthetic invocation `venc_probe [output.h264] [frames]`.
- Add camera mode `venc_probe --vi <sensor-config> <output-prefix> [cycles] [frames]`, writing `<prefix>-main.h264` and `<prefix>-sub.h264`.

- [ ] Add the camera mode: load `SensorCfg`, configure `Vi` main 1280x720 and sub 640x360, start `VencService` with main and sub `EncoderSpec`s, drain both `VencStream`s until each has `frames` frames, write both Annex B files, and print per-cycle encoded bytes, intra count, drop counts, and ION free/capacity.
- [ ] In the camera mode, exercise `request_intra` and a valid `reconfigure` once during a cycle and print the resulting frame and intra information; a rejected reconfiguration should be reported without killing the stream if the probe tests it.
- [ ] Support repeated cycles: each cycle opens a fresh `Vi` and service, encodes the requested frames, stops, drops, prints the pool free/capacity check, and exits nonzero on any error or leak.
- [ ] Run package gates and the ARM release build of `vi_probe` and `venc_probe`.
- [ ] Stop `vendor-daemon` via the supervisor, run the probe with at least 3 cycles and enough frames to exercise controls, restore the daemon, and verify health.
- [ ] Verify both output files with `ffprobe`/`ffmpeg` (resolution, profile, decode, frame count) and compare bitrate/id/keyframe behavior; run a multi-cycle resource-stability check for fd/maps/RSS and ION pool restoration.
- [ ] Commit with `feat(anyka-sdk): add VI capture/encode probe mode`.

## Task 6: Final gates, review, and implementation outcome

**Files:**
- Modify: `docs/plans/2027-01-01-anyka-sdk-venc-service-design.md`
- Retire: `docs/plans/2027-01-01-anyka-sdk-venc-service.md` only after explicit user permission (AGENTS.md rule 1).

- [ ] Run full package gates: host tests, Clippy `-D warnings`, fmt, rustdoc warnings-as-errors, ARM release builds for library and both probes.
- [ ] Verify worktree is clean and the branch is pushed; record any hardware deviations in the design's `## Implementation outcome` section.
- [ ] Run a fresh review of the whole branch and address findings.
- [ ] Update the design outcome with measured probe results, test counts, and deviations; do not delete the plan without explicit permission.
- [ ] Commit the outcome and push; report results and remaining permission/retirement needs.

