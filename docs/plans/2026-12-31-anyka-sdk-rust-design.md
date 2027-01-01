# Anyka SDK Rust replacement — design

Date: 2026-12-31
Status: accepted; H.264 validated on hardware, AAC pure-Rust prototype too slow, public fixed-point vo-aacenc benchmarked and recommended, daemon integration in progress
Reference: `docs/reference/anyka-sdk-inventory.md`
Deep dive: `docs/reference/anyka-codec-deep-dive.md`

## Goal

Replace the Anyka SDK wrapper libraries that `vendor-daemon` depends on with a
Rust `anyka-sdk`, then replace the C daemon with a Rust binary. The camera should
keep the same video, OSD, imaging, live-audio, and event-audio behaviour while
the daemon loses the C wrapper stack, its `--allow-shlib-undefined` link hacks,
and its two IPC stubs.

H.264 is a Rust port of the public Hantro 8290 stack, not an FFI dependency on
`libakstreamenc`; its bench-camera probe passed on 2027-01-01. AAC-LC has a
pure-Rust implementation using `rusty_aac` 2.3.1 (Apache-2.0), but the ARMv5TE
measurement shows it is only near real-time at 8 kHz mono and too slow at
16 kHz and above, so `libakaudiocodec` FFI remains the AAC path for now.
Everything else in the daemon's reachable vendor set is still to be ported.

## Success

- The C daemon can be replaced on the bench camera without changing the ONVIF
  process, sockets, shared-memory ring, or output streams.
- The Rust daemon links no `libplat_*`, no `libmpi_*`, no `libakstreamenc`, and
  no `libakaudiocodec` when the pure-Rust codecs are used.
- Main/sub video and AAC audio survive start/stop cycles and a 24-hour run at
  least as well as the C daemon.
- `libakv_encode`, `libplat_drv`, `libplat_venc_cb`, `libplat_ipcsrv`, the
  diagnostic IPC registration, and the audio-filter dependency are gone from the
  shipped payload.

## Non-goals

- Porting every exported SDK function. Only the reachable daemon surface and the
  transitive helpers it needs are in scope.
- Writing a new H.264 or AAC encoder from scratch. H.264 reuses the public
  Hantro 8290 implementation; AAC-LC reuses `rusty_aac`.
- Changing ONVIF services, PTZ, Wi-Fi, anyka-init, or WebUI behaviour.
- Changing the daemon-to-onvif-rust protocol or ring-buffer layout in this
  project.
- Merging `vendor-daemon` into `onvif-rust` before the SDK replacement is stable.

## Approaches considered

### A. FFI-only Rust daemon

Write Rust glue that calls the existing vendor libraries directly. This is the
fastest route to removing the C daemon, but it leaves every C SDK wrapper and
all the binary blobs in place. It does not meet the goal. Rejected as the target,
though a single-function probe may still use the vendor libraries to establish
the oracle.

### B. Port the wrapper layers with both codecs behind FFI (initial baseline; now fallback)

Implement the Linux/ISP/V4L2/ION/PCM layers, the encoder orchestration, OSD, and
daemon in Rust. Keep `libakstreamenc` and `libakaudiocodec` behind narrow Rust
wrappers. This removes the large, fragile C surface and the dead links. It was
the initial recommendation, but the public Hantro 8290 stack makes H.264 FFI
unnecessary; it remains the fallback if the reuse path does not validate.

### C. Pure-software H.264/AAC codecs

Use generic Rust or other software codecs and leave the HX280 unused. This is
not realistic for 720p H.264 on the single ARMv5TE core. It remains only as a
possible AAC option, to be benchmarked separately.

### D. Reuse the public Hantro 8290 H.264 stack (chosen)

The AK3918EV200 uses Hantro/On2 8290 (ASIC ID `0x82900760`). OpenIPC has both a
GPL-2.0-or-later V4L2 driver (`ak-venc`) and an MIT user-space library
(`libxmvenc`) for this core. The hardware writes slice NALs; the CPU only writes
SPS/PPS, applies rate control and programs the register sequence. We port the
H.264, rate-control and register logic from the GPL `ak-venc` driver into
`anyka-sdk`: it targets the exact Anyka EV200/EV300 hardware, is modular, and
its license fits this GPLv3 repository. `libxmvenc` remains a code reference.
The userspace integration replaces the driver's V4L2 plumbing with UIO/ION and
removes `libakstreamenc`.

Using a separate daemon is kept for this work because it preserves the existing
crash-only supervision model and lets the C and Rust daemons be A/B compared.
Folding the daemon into `onvif-rust` can be considered after the SDK is stable.

## Design

### Crates

- `cross-compile/anyka-sdk/` — new library crate. It owns Linux interfaces,
  hardware session state, frame ownership, the Hantro 8290 H.264 backend, and
  the pure-Rust AAC-LC encoder. It knows nothing about ONVIF or the daemon
  protocol.
- `cross-compile/vendor-daemon-rs/` — new binary crate, introduced at cutover.
  It owns the control socket, frame sockets, shared-memory ring, and the daemon
  command semantics. Its package name avoids colliding with the C directory; its
  installed binary is still `vendor-daemon`.

Module layout for `anyka-sdk`:

```text
src/
  lib.rs
  error.rs          typed errors; no global error-number side channel
  frame.rs          borrowed capture frames, owned encoded frames, timestamps
  sys/              V4L2, ioctl, UIO/ION, mmap, PCM ioctls, pthread attrs
  isp/              /dev/isp_char client and typed ISP structures
  vi/               sensor matching, V4L2 USERPTR capture, frame lifecycle
  vpss/             ISP wrappers, OSD user params, masks where needed
  venc/             capture/encode service, Hantro 8290 H.264, stream queue
  osd/              glyph/font rasterisation and OSD regions
  audio/            AI/AO PCM paths and the pure-Rust AAC-LC encoder
  codec/            FFI fallback seams only
```

`sys` and `codec` are the only modules allowed to contain `unsafe`; low-level
register access stays behind them. Everything above them exposes safe Rust
types.

### Session and ownership model

One `Vi` owns the single `/dev/video0` session and the four USERPTR buffers.
Capture lends a frame to the encoder service; the frame is returned to the V4L2
queue only after every registered encoder is done with it. Main and sub encoders
share that capture service, matching how the shipped `libmpi_venc` runs one
capture thread for encoders on the same VI handle.

Encoding produces owned `EncodedFrame` values. The daemon consumer takes one and
drops it after writing the ring slot; freeing happens on drop. The first port
keeps the vendor-required copy boundary if the codec library needs one, then
removes copies only after measurements prove a specific copy is removable.

OSD regions own their DMA buffers for the life of the region. `Osd` keeps only
the state needed to redraw requested rectangles; it does not cache every string
in a separate heap copy.

Audio handles follow the same pattern: `Ai` produces PCM frames, `Aenc` consumes
them and yields encoded packets, and `Ao` consumes PCM playback. Audio capture
and output keep their existing fixed-period buffer sizes.

### Threading and process model

`anyka-sdk` uses standard threads and condition variables rather than Tokio; the
daemon is a blocking hardware bridge, not an async service. Capture and encode
workers keep the shipped priority and stack settings where they matter
(`0x32000` stack and priority `0x5a` in the shipped encoder service).

The daemon stays a separate process and keeps the crash-only rule: an
unrecoverable SDK failure or a wedged hardware call exits the process and lets
`anyka-init` restart the pair. A Rust `JoinHandle` cannot bound a call stuck in
the vendor codec, so the process boundary is the recovery mechanism, not a
blocking join.

### Codec integration

H.264 is ported from the GPL-2.0-or-later OpenIPC `ak-venc` H.264 path into
`anyka-sdk`. It maps `0x20020000` from `/dev/uio0`, allocates DMA from one ION
PMEM pool, polls the encoder status, writes SPS/PPS and applies rate control on
the CPU while the core writes slice NALs. `libxmvenc` is a code reference only.
`libakstreamenc` stays behind the FFI wrapper documented in the deep dive only
as a fallback until the public port is validated on the bench camera.

AAC-LC is implemented in `audio::aac` on `rusty_aac` 2.3.1 (Apache-2.0, scalar,
no C/FFI). It takes interleaved 16-bit PCM, applies the vendor default bitrate
table, and emits raw AAC access units or 7-byte-header ADTS frames. Encoding is
streaming with the crate's two-frame lookahead; tests validate frame cadence,
raw/ADTS output and decoding at 8 kHz mono and 48 kHz stereo. A
`libakaudiocodec` FFI fallback is kept only until ARMv5TE real-time performance
and low-bitrate quality are validated; no decoder or filter symbols are linked
from Rust.

### Error handling, logging, and protocol

The SDK returns `Result<T, Error>` with typed errors for invalid arguments,
not-ready state, device errors, and timeouts. The daemon maps those to the
existing response status values and preserves the existing log path and the
event names the diagnostics view reads.

IPC details remain in `vendor-daemon-rs`: control requests, object tokens, the
three frame sockets, and the shared-memory ring keep their current ABI. That
lets the C daemon be swapped under the already-running onvif-rust without any
ONVIF change, and it gives the A/B test a clean control.

### Memory

The fixed DMA costs stay visible and fixed: the four VI USERPTR buffers, OSD
regions, and the encoder's physical work buffer. No hot path allocates an
unbounded queue, and log volume stays bounded. Host tests and device smoke runs
record peak RSS and `/proc` memory; a regression over the C daemon blocks the
cutover.

Codec callbacks allocate with libc-compatible allocation functions rather than
a second Rust allocator domain, so the codec's free path and the daemon's memory
accounting cannot disagree.

### Dropped pieces

- `libakstreamenc`: replaced by the public Hantro 8290 H.264 backend; FFI only
  as fallback.
- `libakv_encode`, `libplat_drv`, `libplat_venc_cb`: not referenced by the
  reachable graph.
- `libplat_ipcsrv` and the SDK command-server registration: the daemon never
  starts a command server.
- `osd_ipcsrv_stubs.c`: its only job was satisfying the missing
  `ak_cmd_register_module` exports.
- `libakaudiofilter`: verified unused on the daemon path. Shipped AI opens the
  filter only when resampling is enabled; the daemon disables it before starting
  capture. AO does the same. The Rust port does not load the filter library.

### Verification

- Host tests cover all state machines, parsers, queue/eviction logic, and error
  mapping with fake OS/codec traits. Pure logic is testable without hardware.
- Cross-compiled probes cover layout/ABI checks and device smoke tests for VI,
  VENC, OSD, AI/AAC, and AO. They run while the C daemon is stopped, because the
  camera devices are single-owner.
- The C daemon remains the oracle during the port. Compare frame properties,
  decoded H.264 output, audio duration/format, OSD pixels, start/stop cycles,
  FPS, drop behaviour, and RSS.
- Cutover uses the normal A/B bundle and supervisor; keep the C daemon image as
  the rollback for at least one fleet release.

### Constraints

- Target remains `armv5te-unknown-linux-uclibceabi`; 64-bit atomics are not
  available. Use the vendored toolchain and the existing workspace settings.
- No new heavyweight dependency: `libc` plus the workspace's existing error/log
  crates are enough for the SDK.
- Do not use the reference source's version as truth. Where source and binary
  differ, the shipped binary defines the behaviour.
- Keep `unsafe` out of the safe API and document every unsafe block with its
  invariant.

## Decisions

1. Adopt the public Hantro 8290 stack for H.264 by porting the GPL
   `ak-venc` H.264/rate-control/register code to Rust and driving it through
   UIO/ION. `libxmvenc` is a reference; `libakstreamenc` FFI is the fallback.
2. Keep `libakaudiocodec` FFI as the AAC path until the public fixed-point
   `vo-aacenc` (Apache-2.0, VisualOn/Stagefright) is integrated and quality
   validated. The pure-Rust `rusty_aac` 2.3.1 prototype measured 7.86 s wall
   for 8 s of 8 kHz mono, 7.52 s for 4 s of 16 kHz mono, and 8.72 s for 1 s of
   48 kHz stereo on ARMv5TE; the `vo-aacenc` fixed-point C build measured
   0.20-0.30 s for the same clips and is the recommended replacement.
3. Keep `vendor-daemon` as a separate process and preserve its IPC ABI through
   the port, rather than folding it into `onvif-rust` now.
