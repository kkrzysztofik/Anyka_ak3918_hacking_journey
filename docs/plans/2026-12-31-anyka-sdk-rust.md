# Anyka SDK Rust implementation plan

Date: 2026-12-31
Design: `docs/plans/2026-12-31-anyka-sdk-rust-design.md`
Status: in progress; H.264 and fixed-point AAC backends implemented in `anyka-sdk`, daemon/cutover phases pending

This is a working plan. Retire it in the commit that ships the port, moving
deviations into the design's Implementation outcome section.

## Ground rules

- Load the vendored toolchain from the repo root with `source ./setenv.sh`.
- Host tests use `--target x86_64-unknown-linux-gnu`; the default target is the
  camera's ARMv5TE target.
- Start each phase with tests for the pure logic, then add the hardware edge.
- Do not change or delete the C `vendor-daemon` before Phase 6; it is the oracle
  and live fallback. Do not run two VI/VENC owners at once on the camera.
- Keep changes inside `anyka-sdk` and `vendor-daemon-rs` until Phase 6. ONVIF,
  WebUI, and anyka-init changes stay out.
- Where the reference source and the shipped binary disagree, the binary and
  the on-camera probes win.

## Phase 0 — Pin the oracle

**Work**

- Record the exact codec-library version strings and SHA-256 hashes used for
  the port, and make the deploy/package check fail if either changes.
- Capture the C daemon baseline on the bench camera: main/sub resolution, FPS,
  SPS/PPS, AAC format and duration, RSS/CPU, startup logs, and one
  10x main/sub start-stop cycle.
- Keep a 60-second reference recording and the logs with the port, or record
  their location in the reference doc if they are too large for git.
- Confirm the SoC is AK3918EV200 and the encoder reads ASIC ID `0x82900760`.
  Record the exact commit/branch and license of the chosen public Hantro 8290
  stack (OpenIPC `ak-venc` GPL-2.0-or-later, with `libxmvenc` MIT as a
  reference) and compare its register/header behaviour with the vendor library.
- Recheck the mapped V1.10.07 callback table and derive the public struct
  offsets against the UVC `video_stream_lib.h` and the shipped binary as the
  FFI fallback. Do the same for the `_SD_Encode_*` ABI against the shipped
  `libakaudiocodec` V1.16.00.
- Record the verified no-filter audio path: the daemon disables resampling, and
  shipped AI/AO open `libakaudiofilter` only in the resampling path.

**Exit**

Baseline is recorded; ABI questions have written answers; no production files
changed except the reference doc and package metadata if it is needed to pin
hashes.

## Phase 1 — `anyka-sdk` skeleton and host-tested core

**Work**

- Add `cross-compile/anyka-sdk/` to the workspace with the module layout from
  the design. Start with no hardware calls.
- Add the typed error, timestamp, frame, encoder-setting, sensor-config, and
  bounded stream-queue types with host tests. Use `mockall` for the OS and codec
  traits, matching the existing Rust test style.
- Add the `sys` boundary traits for ioctl, mmap/pmem, and device open so the
  state machines can be tested with a fake.
- Add compile-time size/alignment assertions for the FFI structs defined so
  far. No encoder/hardware library is opened in this phase.
- Add the workspace/package test commands to the relevant docs if the new crate
  changes the standard command set.

**Exit** (run from `cross-compile/` with the vendored toolchain)

```bash
$CARGO fmt --check
$CARGO clippy --target x86_64-unknown-linux-gnu -p anyka-sdk --all-targets -- -D warnings
$CARGO test --target x86_64-unknown-linux-gnu -p anyka-sdk
$CARGO build --release -p anyka-sdk
```

No main/sub stream changes yet; the C daemon is still the only owner.

## Phase 2 — UIO/ION, ISP, VI, and VPSS

**Work**

- Port the used `libakuio` subset: ION/pmem allocation and address translation,
  UIO register mapping, and the cache/IRQ helpers the encoder and VI need.
- Implement the `/dev/isp_char` ioctl layer. Shipped VI imports 94 `AK_ISP_*`
  wrappers, plus direct daemon controls; generate the typed command table from
  `ak_isp_char.h` and cover all reachable calls, not only the daemon's direct
  five. Keep the ioctl numbers and structures in one module.
- Implement VI: sensor-config file/directory matching, `/dev/video0` open,
  four USERPTR buffers from one aligned pmem allocation, capture on/off, frame
  get/release, and event/frame timestamps. Preserve the zero-copy frame layout
  (main, then sub, then third channel), slot release on the last refcount, and
  the camera's resolution/fps validation and skip-frame behaviour.
- Implement the VPSS helpers the daemon uses and the OSD/ISP user-param calls
  VI and OSD need. Keep ISP and VI in the same crate; do not reproduce their
  circular library boundary.
- Add a `vi_probe` example that opens, captures a fixed number of frames, checks
  dimensions/format, and closes. Use it only with the C daemon stopped. Capture
  a raw frame once from the C oracle separately if the byte layout needs
  side-by-side evidence.
- Exercise open/close and capture-on/off repeatedly and watch RSS and
  `/proc` mappings for leaked pmem/UIO mappings.

**Exit**

Host tests pass; ARM build works; `vi_probe` captures both main and sub at the
expected sizes on the bench camera; no mapping growth over repeated runs. The
daemon still uses the native libraries.

## Phase 3 — H.264 backend via the public Hantro 8290 stack

**Decision gate (settled)**

- Chosen: port the H.264-only logic from OpenIPC's GPL-2.0-or-later `ak-venc`
  driver into Rust: SPS/PPS and Annex B writer, fixed-point rate control,
  Hantro 8290 field/register table and register sequence, and GOP/session
  state. `libxmvenc` is a reference only. Keep the FFI wrapper below as the
  fallback until hardware validation passes.

**Work**

- Port the H.264-only part of the chosen public stack: SPS/PPS and Annex B
  writer, H.264 rate control, Hantro 8290 field/register table and the register
  sequence. Drop its H.265/HEVC, JPEG, XM MMZ/VI and `/dev/h264`-specific pieces.
- Replace the public stack's XM hardware plumbing with Anyka's: map
  `0x20020000` via `/dev/uio0`, allocate DMA via `/dev/ion`, poll status (or use
  UIO IRQ) instead of `/dev/h264`'s wait ioctl, and feed frames from our VI
  layer.
- Implement the capture/encode service: serialize access to the Hantro core
  across main and sub, keep one capture worker and one encode worker with
  bounded per-encoder queues, and preserve the shipped thread stack/priority
  settings where they matter.
- Implement the daemon's encoder surface: open/close, request/cancel stream,
  get/release stream, GOP/rc/iframe/method/check-scene setters. Preserve the
  load-bearing open-time policy from `handlers_venc.c` (scene check off,
  `METHOD_ISIZE_CTRL`, GOP set plus readback) and the frame timestamp, sequence
  number, frame type, and ownership semantics.
- Add host tests for queue behaviour, start/stop ordering, duplicate stream
  handles, SPS/PPS/register writing, and errors. Use the public stack's host
  tests and, if useful, OpenIPC/qemu-bench's H8290 model.
- Add a `venc_probe` example that encodes main and sub for a fixed duration and
  writes Annex B files. Decode them with ffprobe/ffmpeg; compare resolution,
  profile, frame count, and bitrate with the Phase 0 baseline. Repeat ten
  open/encode/close cycles and watch RSS/fd/mappings.

**Fallback**

If the public stack cannot be validated, implement the previously planned
`codec::streamenc` FFI wrapper (`libakstreamenc` V1.10.07 callback table and
layouts from the deep dive). This fallback is not expected to be needed.

**Exit**

Both channels encode continuously without loading `libakstreamenc`; the stream
files decode cleanly; IDR/GOP and bitrate changes requested through the API
take effect; repeated open/close does not leak or wedge. No `libplat_*`,
`libmpi_*`, or vendor H.264 library is linked by the probe.

## Phase 4 — OSD

**Work**

- Port the used OSD drawing path: init, rectangle enable/position, font load,
  string drawing, colour/alpha/edge, and destroy.
- Keep font and glyph data with the OSD module; draw into pmem-backed buffers
  and hand their physical addresses to VPSS/ISP user params, including the
  cache maintenance the shipped path requires.
- Add host tests for glyph/rect geometry and clipping. Add an on-camera test
  that renders a timestamp and a static label on both channels and captures
  the result from the stream.

**Exit**

OSD is visible in both main and sub streams, updates at the requested rate, and
survives redraw/disable/enable without leaking pmem. The OSD path no longer
needs `libmpi_osd` or the `libplat_ipcsrv` registration.

## Phase 5 — Audio input, output, and AAC

**Work**

- Port the used `/dev/akpcm_cdev1` (AI) and `/dev/akpcm_cdev0` (AO) ioctl
  paths: open, format, gain/volume, source, speaker, start/stop, buffer reset,
  frame send/read, and play-status.
- Keep the AAC-LC encoder in `anyka-sdk::audio::aac` on vendored fixed-point
  `vo-aacenc` (Apache-2.0, portable C compiled through `build.rs`): 16-bit
  interleaved PCM, raw AAC access units or 7-byte ADTS frames, vendor default
  bitrates, synchronous 1024-sample frames with partial-block carry and
  a finish that flushes the encoder delay. On the 2027-01-01 camera run, encoder time was 248 ms for
  8 s of 8 kHz mono, 200 ms for 4 s of 16 kHz mono and 280 ms for 1 s of
  48 kHz stereo; all outputs decode as AAC-LC. Keep `libakaudiocodec` FFI as
  the fallback until low-bitrate quality is compared with the vendor stream.
- Use the daemon's no-resample audio path: shipped AI/AO open the filter only
  when resampling is enabled, and the daemon disables it. Equal-rate PCM is a
  pass-through; do not port `libakaudiofilter`. A later feature that enables
  AEC/NR/AGC or real resampling is a new feature/design.
- Keep the daemon's audio settings: AEC/NR/AGC disabled, resample disabled, and
  AO without ASLC/EQ. Do not port unused filter features.
- Add host tests for frame chunking and AAC header mode. Add an on-camera test
  that captures AAC, decodes it with ffmpeg, and plays one event-audio clip.

**Exit**

Live AAC decodes at the configured rate/channels; event audio plays at the
expected speed; repeated audio start/stop returns cleanly; RSS and fds are
stable. `libplat_ai`, `libplat_ao`, and `libmpi_aenc` are no longer linked by
the new path; `libakaudiofilter` is not loaded.

## Phase 6 — Rust daemon and cutover

**Work**

- Add `cross-compile/vendor-daemon-rs/` with the existing control protocol,
  frame notifications, shared-memory ring layout, object-token/epoch checks, and
  crash-only client handling. Keep the socket names and log path compatible.
- Move the push worker logic from `push.c` into the binary, using `anyka-sdk`
  frames and queues. Keep the existing timestamp normalization/forward clamp
  and ring overflow policy; tests should pin them.
- Preserve the existing lifecycle semantics: the first lifecycle client owns
  the session; a client disconnect ends the process; shutdown stops workers
  before tearing down the ring; a wedged hardware call is recovered by process
  exit and the supervisor.
- Add protocol and ring-layout tests beside the daemon, and reuse the existing
  onvif-rust IPC tests as the compatibility oracle.
- A/B test on the bench camera: same ONVIF requests, RTSP/HTTP-FLV playback,
  live audio, event audio, OSD, imaging commands, and start/stop cycles. Record
  RSS, CPU, FPS, drops, and restart count.

**Exit**

- All functional checks pass with the Rust daemon in slot B and the C daemon
  still available in slot A for rollback.
- A 24-hour soak passes without leak, wedge, or unexpected restart.
- `libplat_*`, `libmpi_*`, `libakstreamenc`, `libakaudiocodec`, and the
  diagnostic stubs are gone from the Rust daemon's link line when the pure-Rust
  codecs pass validation; only an explicitly enabled FFI fallback may remain.
- The C daemon has not been deleted yet in this phase's first commit.

## Phase 7 — Remove the C stack and retire this plan

**Work**

- After one stable fleet release, remove the C vendor-daemon sources and the
  unused vendor libraries from `cross-compile/vendor-daemon/lib/`, the build,
  and the SD-card payload. Keep only an explicitly enabled codec FFI fallback,
  if one is still used, and the required loader/libc runtime files; H.264 is
  handled by the Rust backend and AAC-LC by the vendored fixed-point encoder.
- Remove stale comments and docs that imply the C daemon or the 18-library link
  set still exists. Update `video-flow.md` and the new inventory where facts
  changed.
- Move deviations and actual outcomes into the design's Implementation
  outcome section, then delete this plan file in the shipping commit, as
  required by the repository documentation policy.
- Open separate designs only if needed for folding the daemon into
  `onvif-rust`; the H.264 and AAC codec reuse is part of this plan.

**Exit**

The default payload boots with the Rust daemon, the C daemon is gone from the
tree, only the declared vendor blobs remain, and the reference/design docs
describe the shipped architecture.

## Optional follow-ups (not part of this plan's exit)

- Compare the integrated fixed-point AAC encoder with the vendor AAC stream at
  the daemon's low mono bitrates before removing the `libakaudiocodec` FFI
  fallback; real-time CPU and decode conformance are already validated on the
  camera.
- If the preferred public Hantro 8290 port cannot be validated, fall back to
  the `libakstreamenc` FFI wrapper in Phase 3; do not write a new H.264 encoder
  from scratch.

## Quality gates per phase

For any Rust change:

- `$CARGO fmt --check`
- `$CARGO clippy --target x86_64-unknown-linux-gnu -- -D warnings` (or the
  affected packages while the crate is new)
- `$CARGO test --target x86_64-unknown-linux-gnu`
- ARM release build with the vendored toolchain.
- Hardware smoke only after the C daemon is stopped; record the exact camera and
  library versions in the result.
