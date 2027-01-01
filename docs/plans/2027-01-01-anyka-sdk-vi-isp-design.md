# Anyka SDK VI/ISP capture — design

Date: 2027-01-01
Status: implemented and hardware-validated (`192.168.2.198`, 2027-01-01); see `## Implementation outcome`.
Implementation plan: retired (recoverable from git history)
Parent design: `docs/plans/2026-12-31-anyka-sdk-rust-design.md`
Parent plan: `docs/plans/2026-12-31-anyka-sdk-rust.md`
Reference evidence: `docs/reference/anyka-codec-deep-dive.md`, `docs/reference/anyka-sdk-inventory.md`

## Intent

The H.264 and AAC-LC backends are implemented and validated, but the camera's
video path still comes from the C `libplat_vi` and `libmpi_venc` libraries.
This design covers the next step in the parent plan: port only the VI/ISP
capture path needed to deliver real sensor frames to Rust, prove it with a
`vi_probe`, and compare it with the shipped C path. It does not add the VENC
capture/encode service, OSD, VPSS helpers, live ISP controls, or daemon
integration.

The goal is a clean, reviewable hardware milestone: a Rust binary can load the
camera's sensor/ISP configuration, initialize the ISP, configure main and sub
channels, capture frames through V4L2 USERPTR, and release them safely without
linking any vendor video library.

## Design principles

`anyka-sdk` is the intended direct interface for the Rust application. The
vendor-daemon IPC layer is transitional and will be removed, so its wire
structs, command ordering, and compatibility shims must not leak into the SDK
API. Preserve hardware-required behavior (buffer floors, 3D-NR reference
geometry, private V4L2 commands) because the device needs it, but use clean
Rust types, typed errors, RAII frame leases, and caller-owned shared state.

## Goals

- Load and match the existing sensor ISP config (`/data/sensor/isp_gc1084.conf`
  on the bench camera), including the day-mode subfile and the v3/v4 module
  compatibility the shipped config needs.
- Open `/dev/isp_char` and `/dev/video0`, initialize the ISP from the loaded
  config, and keep the ISP device owned by the VI session.
- Configure crop and main/sub resolutions with the vendor's alignment, range,
  and V4L2 private-control behavior, using normalized Rust types.
- Allocate the shipped 3D-NR reference buffer and register its addresses on the
  first channel setup.
- Allocate four V4L2 USERPTR buffers from the shared ION pool, stream on/off,
  dequeue frames, drop startup/bad frames, and return owned main/sub frame
  slices with the vendor timestamp and sequence semantics.
- Return the slot to V4L2 only when the last frame handle is dropped; expose
  enough of the slot's physical address/layout for the next phase's H.264
  service to use zero-copy frames.
- Add a host-tested pure layer, mockable V4L2/ISP boundaries, and a hardware
  `vi_probe` example with a C-oracle comparison.

## Non-goals

- The VENC capture/encode worker, per-channel encoder sessions, queues, and
  main/sub concurrency (parent plan Phase 3's remaining service work).
- VPSS helpers, OSD, ISP user params, masks, and the daemon-facing ISP
  controls (AE/AWB/BLC/effects/day-night).
- Changing H.264 or AAC behavior; in particular, the H.264 backend remains I420
  and the existing tests and probes must keep passing.
- Replacing `libmpi_venc`, `libmpi_osp`, `libplat_vpss`, or any vendor library
  outside the capture path. The C daemon remains the live owner.
- Storing or rewriting ISP config files; `styleId` setters and config upload are
  out of scope.

## Anti-goals

- Do not silently mask ISP or V4L2 failures. Startup failures must name the
  failed step and code; non-fatal module writes are recorded for the probe.
- Do not add a vendor FFI dependency to make capture easier. The capture probe
  must link no `libplat_*` or `libakispsdk`.
- Do not make the new code depend on the C daemon's process layout, global
  variables, or startup order beyond the hardware and filesystem inputs listed
  here.
- Do not change buffer sizes, alignment, or private V4L2 parameters to make the
  code cleaner until the hardware oracle shows the change is safe.

## Constraints

- Target is `armv5te-unknown-linux-uclibceabi`; host tests use
  `x86_64-unknown-linux-gnu`. Rust runtime dependencies stay `libc` and
  `thiserror`; `mockall` is dev-only if used.
- Only the C daemon or this capture client may own `/dev/video0` and the ION
  reserved region at a time. `IonPool` claims the whole reserved region, so the
  probe can only run with `vendor-daemon` stopped.
- One `/dev/video0` session serves both main and sub channels; the main and sub
  frames are views into the same dequeued V4L2 buffer.
- The live VI path uses 1280x720 main and 640x360 sub (sensor-native main,
  640x360 sub), even though the ONVIF profile declares 640x480 for sub. The
  probe and buffer tests use the live geometry.
- All unsafe code stays in the low-level `sys` wrappers; `isp` and `vi` expose
  safe Rust types.
- Follow the repository rules: TDD, no production `unwrap`/`expect`, no file
  deletion without explicit permission, and a manual review of every unsafe
  block.

## Approaches

Three approaches were considered before writing this design:

1. **Capture-first (chosen).** Port the minimal V4L2, shared-pool, ISP init/ioctl,
   and VI paths, then validate with `vi_probe` and a C-oracle raw capture. Defer
   VENC, VPSS/OSD, and live ISP controls. This is the narrowest hardware
   milestone and isolates the riskiest bring-up.
2. **Capture to encode vertical slice.** The same port plus the VENC capture/
   encode service, NV12 handling, per-channel H.264 sessions, and queues. It
   would validate the full camera pipeline sooner but combines two hardware
   bring-ups and is a much larger phase.
3. **Vendor FFI bridge first.** Wrap `libplat_vi`/`libakispsdk` behind Rust to get
   real frames quickly, then port beneath it. This reintroduces the libraries we
   are removing and risks the port stalling. It was rejected.

The capture-first approach was chosen. The parent Phase 3 service work remains
the next phase after this one.

## What the shipped path does

These findings drive the boundaries below:

- **ISP startup is the bulk.** `ak_vi_match_sensor` loads a day-mode blob from
  an `isp_*.conf` file. `ak_vi_open` opens `/dev/isp_char` and `/dev/video0` and
  initializes 24 ISP modules (`ISP_BB` through `ISP_HUE`) plus a sensor-register
  block through `/dev/isp_char`. The camera file is about 104 KiB, reports
  version `3.05_032401`, and the reference carries v3-to-v4 zero-extension
  compatibility for older module payloads.
- **The daemon VI surface is small.** It uses match/open/close, get/set channel
  attributes, capture on/off, frame get/release, sensor resolution, flip/mirror,
  and day/night mode. Flip/mirror and day/night are deferred with the live ISP
  controls; the capture path needs the rest.
- **The shipped channel-attribute ABI inverts maxima.** `ak_vi_set_channel_attr`
  takes the main resolution from `res[MAIN].width/height` but takes the
  sub-channel limits from `res[MAIN].max_width/max_height`; most of `res[SUB]`
  is ignored. `ak_vi_get_channel_attr` reports the real sub in `main.max` and
  leaves `sub` zero, which is why the daemon wraps it. `onvif-rust` deliberately
  sends `main={1280,720,640,360}` and `sub={640,360,1280,720}` for the bench
  camera. The SDK deliberately does not copy this wire layout; its API uses
  normalized crop/main/sub fields and queries the sensor maximum from the
  device. Any old wire mapping belongs to the retiring daemon layer, not to the
  SDK.
- **Capture is V4L2 USERPTR with four buffers.** One `/dev/video0` session
  produces both channels. Each buffer is one contiguous block containing main
  data, then sub data, then a third channel and motion-detect area. The main
  and sub lengths are `width * height * 3 / 2`.
- **The buffer size formula is quirky.** Main allocation is sized from the
  sensor maximum (the reference's decoded `main.max`). Sub allocation uses at
  least 640x480 even for the smaller 640x360 sub channel, and the third-channel
  allocation follows that same minimum. These quirks are preserved; they are
  believed to be driver requirements.
- **Channel setup also allocates a 3D-NR reference buffer.** On the first
  `set_channel_attr` the shipped library allocates a 1280x960 reference buffer
  (3,686,400 bytes; see below), fills `AK_ISP_3D_NR_REF_ATTR` with its Y/U/V
  physical addresses, and issues `AK_ISP_set_3d_nr_ref_attr`; it keeps the
  buffer for the session.
- **The auto-FPS worker also touches AWB.** `isp_fps_main` writes the AWB step
  and starts a switch-FPS thread. Both are deferred with the live ISP controls;
  the probe captures at the default rate.
- **The shipped VI path does no cache maintenance.** It maps the shared ION
  allocation with the same flags as `IonPool` and never issues `ION_IOC_SYNC`.
  The probe therefore has to prove frame freshness rather than assume it.
 - **The captured layout was expected to be NV12.** The vendor VENC code treats
  the UV plane as interleaved (Y followed by interleaved UV), while the H.264
  backend currently configures I420 input. The bench oracle showed planar I420
  (see Implementation outcome), so the VENC phase should prefer the existing
  I420 path rather than adding NV12 support.
- **Memory is process-exclusive.** `IonPool::new` claims the whole reserved
  region and tracks its own free list. VI, the probe, and the future encoder
  service must share one pool. This phase adds a process-wide claim to
  `IonPool::new` so a second live pool fails with a typed error instead of
  creating overlapping DMA allocations.
- **V4L2 types are not in `libc`.** The needed structures and ioctl constants
  must be defined in the crate for the 32-bit ARM ABI. Host `sizeof` and
  x86_64 struct layouts are not a valid guide.

## Module boundaries and API

```text
src/
  sys/
    v4l2.rs       32-bit ARM V4L2 structs, constants, and safe ioctl wrappers
    isp.rs        /dev/isp_char fd and raw ioctl call wrapper
  isp/
    mod.rs        SensorCfg, ISP session, startup sequencing, diagnostics
    config.rs     isp_*.conf matching, subfile selection, day-mode extraction
    modules.rs    module ID to payload length and ioctl write table
  vi/
    mod.rs        Vi session, ChannelAttr, capture lifecycle
    frame.rs      ViFrame leases, slot states, requeue on last drop
  examples/vi_probe.rs
```

`sys/v4l2.rs` is the only module that issues V4L2 ioctls. `sys/isp.rs` is the
only module that issues `/dev/isp_char` ioctls. Both use fixed-width ARM-layout
structures and keep `unsafe` small and documented.

Public API shape:

```rust
pub struct SensorCfg { /* loaded day-mode ISP blob and provenance */ }
impl SensorCfg {
    pub fn load(path: &Path) -> Result<Self, IspError>;
}

pub struct Vi { /* shared capture session */ }
impl Vi {
    pub fn open(cfg: &SensorCfg, pool: IonPool) -> Result<Self, ViError>;
    pub fn sensor_resolution(&self) -> Result<Resolution, ViError>;
    pub fn set_channel_attr(&mut self, attr: ChannelAttr) -> Result<(), ViError>;
    pub fn capture_on(&mut self) -> Result<(), ViError>;
    pub fn capture_off(&mut self) -> Result<(), ViError>;
    pub fn get_frame(&mut self, timeout: Duration) -> Result<ViFrame, ViError>;
    pub fn isp_diagnostics(&self) -> &[IspDiagnostic];
}

pub struct ViFrame { /* owned lease on one V4L2 buffer */ }
impl ViFrame {
    pub fn timestamp_ms(&self) -> u64;
    pub fn seq(&self) -> u64;
    pub fn main(&self) -> &[u8];
    pub fn sub(&self) -> &[u8];
    pub fn main_len(&self) -> usize;
    pub fn sub_len(&self) -> usize;
}
```

`ViFrame` is `Clone` and `Send`. Clones share the same slot; the last clone's
drop performs `QBUF`. The main/sub physical addresses and offsets are available
inside the crate for the next phase's VENC service, but the daemon-facing public
surface only needs the slices and metadata. `ChannelAttr` carries normalized
`crop`, `main`, and `sub` resolutions; the sensor maximum is queried with
`sensor_resolution()`, not encoded in the attribute. `set_channel_attr` aligns
width to 32 and height to 8, validates main against the sensor resolution and
the library's supported range (observed 640..1280 by 480..960), requires sub
width 18..=640 and height 18..=480 (the shipped setter's sub validation), sub
<= main, and a positive aligned crop inside the sensor. The probe uses main
1280x720, sub 640x360, crop 1280x720. The old inverted-max wire layout is not
part of this API.

## Sensor config and ISP startup

`SensorCfg::load` ports the read-only half of `isp_cfg_file.c` and the
match logic in `ak_vi.c`/`isp_main.c`:

- Accept either a file path or a directory. For a directory, read
  `/sys/ak_info_dump/sensor_if` to choose the MIPI-named or DVP `isp_*.conf`
  candidates, sort candidate names for deterministic selection, and stop at the
  first valid match.
- Read the sensor ID from `/sys/ak_info_dump/sensor_id` (hex) and the style ID
  from `/etc/jffs2/styleId` (absent means zero, one raw byte, matching the
  reference), then select the matching day-mode subfile from the versioned file
  header(s).
- Keep the config file bounded by the reference's 160 KiB limit and make every
  header/offset read bounds-checked. Open each file once, read at most
  `ISP_CFG_MAX_SIZE + 1` bytes, reject non-regular paths, and let the parser
  return typed errors for truncated, mismatched, or unsupported files; it must
  not panic on bad input.
- Separate pure selection/parsing functions from filesystem reads so host tests
  can feed fixture buffers and sysfs values without touching `/sys`.

`Vi::open` performs the ISP startup:

1. Open `/dev/isp_char` (read/write, close-on-exec) and `/dev/video0` (read/write,
   non-blocking, close-on-exec). Any failure closes whatever was opened.
2. Validate the loaded blob as v4 first, then as v3, exactly as the reference
   does. For a v3 module whose payload is shorter than the current v4 layout,
   zero-extend the payload to the v4 length and update its module header before
   writing it. The camera's v3.05 file exercises this path.
3. Apply the 24 module blocks in ID order. `modules.rs` holds a table of
   `(payload_len, [write(cmd, offset, len)])` per module. This uses raw config
   bytes and the reference's ioctl command numbers, so the crate does not need
   Rust mirrors of every large ISP tuning struct. The table's sizes and the
   command numbers are pinned by tests against the vendor headers.
4. Send the sensor-register block through the `AK_ISP_INIT_SENSOR_DEV` ioctl
   with the small typed wrapper the kernel expects. The config buffer stays
   alive for the ioctl.
5. Keep the `/dev/isp_char` descriptor and the loaded config in the VI session
   until close, so a later phase can add mode switching and get/set controls
   without reopening the device.

Individual module-write failures are non-fatal, as in the reference, because
the shipped config includes modules that a fixed-focus sensor may not support.
They are recorded as diagnostics (module ID, command, errno) for `vi_probe` to
print. Config validation, device open, sensor-load, and V4L2 failures are fatal.

Not ported in this phase: ISP get/set controls, AE/AWB helper logic (including
the AWB-step write done by `isp_fps_main`), day/night mode switching, the
auto-FPS worker, anti-flicker state, and VPSS/OSD user params. The 3D-NR
reference allocation is included because the shipped channel setup performs it.
`ISP_EXP`'s pure user-space FPS state is not needed for static capture; if the
hardware probe shows otherwise, add only the missing piece.

## VI capture and memory

`Vi::open` opens V4L2 after the ISP init succeeds. `set_channel_attr` performs
the crop and channel setup: `VIDIOC_CROPCAP` for sensor bounds, `VIDIOC_S_CROP`, a
main `VIDIOC_S_FMT` with `V4L2_PIX_FMT_YUYV` and interlaced field (as the
reference does), and the private `VIDIOC_S_PARM` sub-channel command carrying
the reference's private channel-format structure. The private constants and
structure layout are taken from the reference headers and pinned by tests.
On its first call, `set_channel_attr` also allocates the 3D-NR reference buffer
from the shared ION pool and registers its Y/U/V physical addresses with
`AK_ISP_set_3d_nr_ref_attr`. The camera's shipped `libplat_vi.so` reserves
1280x960 as `3*w*h` = 3,686,400 bytes: `2*w*h` (2,457,600) for Y and `w*h/2`
(614,400) each for U and V. The repository's C source computes a smaller
2.25x layout, but the device binary is authoritative and the SDK matches it.
The buffer stays alive for the session and is freed on close. The auto-FPS
worker and AWB-step write are not started here.

Capture buffer math is a pure function, tested before any ioctl:

```text
main_len  = 3/2 * main_w * main_h          (visible channel 0)
sub_len   = 3/2 * sub_w * sub_h            (visible channel 1)
main_cap  = 3/2 * sensor_w * sensor_h      (allocation for channel 0)
alloc_sub = 3/2 * max(sub_w, 640) * max(sub_h, 480)
ch3_cap   = 3/2 * max(sub_w, 640) * max(sub_h, 480)
md_bytes  = VPSS_MD_DIMENSION_H_MAX * VPSS_MD_DIMENSION_V_MAX * 2
reserve   = 128
slot_len  = align_up(main_cap + alloc_sub + ch3_cap + md_bytes + reserve, 4096)
```

`main_len` and `sub_len` are the visible slices; the rest is reserved for the
driver's third channel and motion data. The main slice starts at offset 0 and
the sub slice starts at `main_len`; the extra allocation and offset behavior
are preserved from the reference. Unit tests pin the live 1280x720 main /
640x360 sub / 1280x720 sensor vector, a 640x480 sub case that exercises the
allocation floor, and a small-sensor fallback. For the live vector one slot is
2,306,048 bytes; four slots (about 8.8 MiB) plus the 3D-NR buffer (about 3.5 MiB)
use roughly 12.3 MiB of the 24 MiB reserved region, leaving limited headroom for
the next phase's encoder buffers.

`capture_on` allocates one `IonBuffer` per V4L2 slot (four total) from the
caller's shared pool, issues `VIDIOC_REQBUFS` for four USERPTR buffers, queues
all four, starts the stream, and performs the vendor startup frame drops. The
reference allocates one larger pmem block and splits it; the V4L2 USERPTR
contract only requires each queued user pointer to be valid, so separate
allocations are simpler. If the camera driver turns out to require one
contiguous allocation, switch the allocation helper to one buffer plus four
views without changing the slot/frame API.

The capture path performs no ION cache maintenance, matching the shipped VI
path (the same allocation flags, no `ION_IOC_SYNC`). That is a hypothesis to
verify, not an assumption: the probe must show that consecutive frames change
and contain live-looking pixel data. Stale or unchanged frames are a blocking
result; if they appear, add explicit cache sync or uncached mapping in
`sys::ion`/the frame read path and retest.

Buffers stay allocated for the life of the `Vi` and are freed on close. A
repeated `capture_on`/`capture_off` reuses them, re-requests four USERPTR
buffers, restarts the stream, and resets the startup drop window. `capture_off`
stops the stream; it does not issue `REQBUFS(0)`, because the camera driver
returns `EINVAL` for that ioctl. The next `capture_on` re-requests four buffers,
matching the vendor path. `capture_off` fails with `FramesOutstanding` if any
frame handle still exists; this keeps a dequeued buffer from being re-queued
while user code can still read it. If a stop fails, the session retains a
cleanup-required state: `capture_on` and `set_channel_attr` reject with
`CleanupRequired` until `capture_off` retries the stop successfully. Shutdown
does not depend on pending `QBUF` retries; a deferred requeue error is returned
after the stop attempt.

`get_frame(timeout)` uses `poll` plus `VIDIOC_DQBUF`, matching returned buffer
indexes to slots and validating the returned user pointer. It increments the
session sequence for every buffer dequeued by `get_frame` (the four STREAMON
warmup dequeues are not counted), derives the millisecond timestamp
from the V4L2 buffer timestamp, and internally discards startup frames and
frames with a zero timestamp until it can return a usable frame or the
deadline expires. When no slots are queued (all frames leased), the wait does not
poll the driver, so older kernels reporting `POLLERR` for an empty queue do not
produce a false error; a slot release resumes polling. `EINTR`/`EAGAIN` are
retried; a deadline expiry is a typed timeout error. The reference drops four frames at STREAMON and three more in
its first get path; folding both into the capture session keeps that warm-up
semantics while ensuring callers only see usable frames.

Slot ownership is explicit. The shared session owns the four `IonBuffer`s and
the V4L2 descriptor; each `ViFrame` holds an `Arc` lease on one slot. Dropping
the last lease requeues that slot if capture is active. Dropping `Vi` with
frames still alive defers final stream-off/close until those frames are
dropped, because the frames still reference the shared session. The next phase
can hand the same frame handle to both main and sub encoder work without
copying.

## Errors, diagnostics, and logging

`IspError` and `ViError` are `thiserror` enums with contextual variants: config
IO/parse/selection, device open, ioctl operation plus errno, invalid geometry,
buffer allocation, capture state, no frame/timeout, frames outstanding, and
unsupported input. The library does not depend on a logging crate and does not
print. `IspDiagnostic` entries carry non-fatal module failures; `vi_probe`
prints those plus per-frame timing/size summaries. The daemon can later map
these errors to its existing response/log path.

## Testing and hardware validation

Host tests:

- ISP config parsing and selection with synthetic fixture buffers: versioned
  headers, day-mode selection, sensor/style matching, truncated files, and v3/v4
  module length handling.
- Module table coverage: every module ID from `ISP_BB` through `ISP_HUE` has a
  spec; sizes and `(cmd, offset, len)` sequences match values extracted from the
  vendor headers with a throwaway C helper; v3 payloads zero-extend correctly.
- ARM ABI tests: `size_of`/`offset_of` for each V4L2 structure and the V4L2/ISP
  ioctl command constants match C-generated golden values for the 32-bit ARM
  headers. Structs use fixed-width 32-bit fields and explicit padding so host
  tests check the same layout the target uses.
- Clean channel-attribute validation tests: sensor-resolution upper bounds,
  main/sub minima, sub <= main, alignment, and crop rules, with no daemon wire
  encoding in the SDK.
- Channel validation/alignment tests, buffer-size math tests for the live
  1280x720 / 640x360 vector, the 640x480 sub allocation floor, and a small-sensor
  fallback, plus drop-window/sequence/timestamp tests.
 - 3D-NR reference geometry/address math tests (1280x960, 3,686,400 bytes, 2*w*h Y, w*h/2 U/V) and a
  fake ISP test that issues the reference-address write once per session.
- A single-pool claim test for `IonPool::new` (second live pool fails cleanly;
  claim is released when the pool is dropped).
- Capture state-machine tests using a mock/fake V4L2 and ISP boundary: queue
  four buffers, stream on, dequeue/deliver, requeue only on the last frame drop,
  capture_off with outstanding frames, restart, and close cleanup.

Hardware validation on `192.168.2.198`:

1. With `vendor-daemon` stopped (ION and `/dev/video0` are single-owner), run a
   throwaway C oracle built from the shipped `libplat_vi`/`vi_demo` path. Capture
   at least one frame at 1280x720 main and 640x360 sub using the shipped
   library's inverted attribute layout. Record the raw channel layout, timestamps,
   buffer lengths, and whether the chroma is NV12 or planar. This is evidence
   only and is not committed as production code.
2. Deploy `vi_probe` to `/tmp`, run it with `/data/sensor`, capture a fixed
   number of frames (default 10), and verify: sensor resolution, main/sub sizes,
   both slices are present, non-uniform, and differ between consecutive frames,
   timestamps increase at the sensor frame interval, sequence numbers are
   monotonic, and the first frames are dropped as intended.
3. Run repeated open/capture/capture_off/close cycles in one process and from the
   shell, plus intra-session `capture_off`/`capture_on` restarts. Check ION free
   bytes return to baseline, open fd count does not grow, RSS/mappings do not
   grow, the 3D-NR and four capture buffers are released, and the probe links no
   vendor video library.
4. Re-enable `vendor-daemon` through the supervisor and confirm `onvif-rust`
   reattaches, normal encoding resumes, and `/api/diagnostics` reports no
   degraded services.
5. Optionally run the throwaway NV12/Hantro check with a synthetic frame and an
   experimental input-format setting, to settle the next phase's format choice.
   The production H.264 backend is not changed in this phase.

The phase exits when the host gates are clean, the ARM example builds, and
`vi_probe` passes those camera checks with services restored.

## Risks and mitigations

- **V4L2/ISP ABI mistakes** could corrupt ioctl structs. Mitigate with fixed-width
  ARM layouts, C-generated golden constants, and host tests before any hardware
  run.
- **ISP config evolution** (v3 vs v4, sensor/style matching). Mitigate by
  porting both paths, bounds-checked parsing, and validating the camera's exact
  104 KiB file.
- **Undocumented ISP startup dependencies** (threads, FPS state, caller order).
  Mitigate by starting with the minimal init path, using the oracle capture, and
  adding only what the hardware evidence requires.
- **Buffer-size/precondition quirks**. Mitigate by pinning the reference formulas
  and drop windows in tests and keeping allocation behind one helper so the
  one-block vs four-block choice can change.
- **Daemon-era assumptions leaking into the SDK**. The vendor-daemon IPC layer
  is temporary. Keep its wire structs and handler ordering out of the SDK; any
  transitional wire mapping belongs to the daemon adapter and is removed with it.
 - **3D-NR memory size/overflow**. The reference buffer is ~3.69 MB and its Y/U/V
  addresses are handed to the ISP. Mitigate by matching the shipped 1280x960
  geometry, allocating from the shared ION pool, and failing cleanly if the
  pool cannot satisfy it.
- **Frame lifetime bugs**. Mitigate by making frame leases own a slot and
  requeue only on last drop; reject capture_off while leases are alive; exercise
  repeated cycles.
- **ION cache freshness**. No sync is used in the vendor path, so correctness
  depends on the ION mapping being coherent for this heap. The probe's
  consecutive-frame freshness check is the gate; if it fails, add the required
  cache operation before continuing.
- **ION exclusivity and budget**. Mitigate by enforcing one live pool in
  `IonPool::new`, sharing it, and making the probe's prerequisite
  (vendor-daemon stopped) explicit. Four slots plus the 3D-NR buffer already use
  about 12.3 MiB of the 24 MiB region, so the next phase needs a buffer budget.
  `IonPool::phys_base` is a hardcoded `0x8000_0000` assumption because ION does
  not report its base; with 3D-NR registration that assumption is now a DMA
  write target, not merely a read address, so a wrong base could corrupt kernel
  memory.

## Decisions and what is left to the builder

The design makes these calls; they can be corrected if the builder check finds
a problem:

- Capture-only scope, with VENC service and VPSS/OSD/live ISP controls deferred.
- `ChannelAttr` is normalized Rust data (`crop`, `main`, `sub`); the sensor
  maximum comes from the device. The retiring daemon wire layout is not part of
  the SDK API.
- The shipped 3D-NR reference allocation/ioctl is included; the auto-FPS worker
  and its AWB-step write are deferred with the live ISP controls.
- No ION cache sync by default; the probe freshness check is the gate, and a
  targeted sync fix follows if stale data appears.
- `IonPool::new` claims one live pool per process and returns a typed error for
  a second pool.
- Raw-byte ISP module table instead of Rust mirrors of every tuning struct.
- Day-mode config only for startup; keep the data for the ISP session lifetime.
- Four separate `IonBuffer`s per capture session, with a documented fallback to
  one contiguous block if the driver requires it.
- Keep module-write failures non-fatal and expose diagnostics.
- Fold the reference's startup drops into the capture session; callers only see
  usable frames; reset warm-up on each capture_on.
- Use `mockall`/a fake V4L2-ISP boundary for state-machine tests.

The implementation plan was retired when this phase shipped; it remains
recoverable from git history.


## Implementation outcome

Implemented on `feat/anyka-sdk-vi-isp` as the low-level `sys::v4l2`/`sys::isp` ABI, pure `isp::config`/`isp::modules`, `isp::start`, `vi::{Vi, ViFrame}`, and `examples/vi_probe.rs`. Host: 153 tests pass; Clippy with `-D warnings`, `cargo fmt --check`, rustdoc with warnings denied, and the ARM release build of `vi_probe` pass. The ARM probe links only `libc.so.0` and `libgcc_s.so.1`; it links no vendor video library.

Bench evidence (`192.168.2.198`, `/data/sensor/isp_gc1084.conf`, sensor `0x1084`, style 0, version `3.05_032401`):

- The camera exposes only `sensor_id` and `reserved_mem_size` in `/sys/ak_info_dump`; `sensor_if` is absent. Directory loading now treats a missing sensor-interface hint as DVP, and the probe loaded `isp_gc1084.conf`.
- The shipped C oracle (`libplat_vi`, 1280x720) reports `set_channel_attr` and `capture_on` returning 0. Its first usable frame has `main_len = 1,382,400`, `sub_len = 345,600`, `seq_no = 4`, and `ts = 16,565,790 ms`, after three failed/dropped attempts. Raw main frames are planar I420 (Y, then U, then V): decoding them as `yuv420p` yields a coherent image, while decoding as NV12 produces severe color tearing. The design's NV12 belief is wrong for this VI path; the existing H.264 I420 layout matches, subject to the next phase's stride/plane checks.
- `vi_probe` passed 12 cycles of 3 frames plus a `capture_off`/`capture_on` restart inside each `Vi` session, 3 cycles of 3 frames plus restarts, and separate-process runs. Every cycle reported sensor 1280x720, the lengths above, non-uniform main and sub slices with distinct consecutive hashes for both, first usable sequence 4 (three startup drops), restarted frames at sequence 10 for the 3-frame cycles (sequence 9 in the 2-frame check), strictly increasing sequence and timestamps within the session, and `pool.free_bytes() == capacity` (25,165,824) after each cycle. During the final monitored 12-cycle run, open fds stayed at 6, mappings at 19, and VmRSS at 732 kB after warmup. Observed timestamp gaps were 60–200 ms because the probe performs full-frame scans on ARMv5TE before reading the next frame; that is a probe-processing limit, not a driver timestamp error.
- The camera's shipped `libplat_vi.so` (md5 `f924ed82e70147046ff460e6b543fe86`) allocates the 1280x960 3D-NR reference buffer as `3*w*h` = 3,686,400 bytes (Y 2,457,600, U and V 614,400 each), not the 2,764,800 bytes computed by the repository C source. The committed disassembly is in `docs/reference/anyka-codec-deep-dive.md`; the SDK and tests match the shipped binary. Capture slots (2,306,048 bytes), the 640x480 sub-allocation floor, and four USERPTR buffers all worked on hardware.
- Review fixes folded in: `get_frame` releases the session mutex while it waits so frame drops can requeue concurrently; `capture_on` aborts driver stream state on error; failed requeues are retried; V4L2 and ISP ioctls retry EINTR; V4L2 poll errors are surfaced; validation failures requeue their slot unless it is leased; channel configuration is cleared before driver setup so a failed setup cannot leave stale geometry (invalid geometry is rejected before changing it); `SensorInitPara` uses a 16-bit count with padding; and `Vi::open` claims a process-wide owner token. Config parsing now uses `subfile_len` and accepts padding, sorts candidates deterministically, matches only `isp_*.conf`/`mipi_N_isp_*.conf`, and keeps `styleId` as the vendor's one raw byte. `SensorCfg` cloning shares its inner data, `DmaBuffer::userptr` rejects 64-bit overflow, production indexing is checked, and `ViFrame` has a `Send + Sync` assertion.
- CodeRabbit review follow-ups: both config loading paths open once and read at most `ISP_CFG_MAX_SIZE + 1` bytes, rejecting non-regular files; `get_frame` skips polling when no slot is queued; stop failures retain `CleanupRequired` for a `capture_off` retry; `capture_off` shuts down without requiring pending `QBUF` retries to succeed; the probe accepts a first usable sequence of at least 4; and public capture APIs have rustdoc (including sequence/lease semantics and error recovery).
- Post-review hardware validation: 3 cycles of 2 frames with one intra-session restart and one lease-saturation check per cycle passed. The camera driver stalled with 3 frames held (a fourth frame did not complete while one buffer remained queued), then capture resumed after releasing one lease; fd=6, maps=19, VmRSS=772 kB after warmup, and the ION pool was restored after every cycle.
- The camera driver rejects `REQBUFS(0)` with `EINVAL`; `capture_off` therefore only stops the stream, and the next `capture_on` re-requests four buffers. Intra-session restart was validated on hardware. A final 2-cycle check on the rebuilt ARM binary (including the ISP EINTR retry) also passed with restarts.
- `vendor-daemon` was disabled through the supervisor for the runs and re-enabled afterwards. It restarted with all three sockets, resumed ~15 fps encoding, and after stream warm-up `/api/diagnostics` reported `status: healthy`, `degraded_services: []`, and a stream frame age of 13–47 ms.

Deviations from the plan/design: the 3D-NR allocation matches the shipped binary's `3*w*h` layout rather than the C source's 2.25x formula; directory matching accepts structured `isp_`/`mipi_1_isp_`/`mipi_2_isp_` names and sorts candidates; a missing `sensor_if` defaults to DVP; `SensorCfg` exposes `source()`, `sensor_id()`, and `style_id()` and shares its data with `Arc`; the parser deliberately requires v3 module lengths of at least the 4-byte header and sensor blocks aligned to 4 bytes, stricter than the vendor's truncation acceptance; `capture_off` does not free buffers because the driver rejects `REQBUFS(0)`; and the actual chroma layout is planar I420, not NV12, so the next phase should prefer the existing I420 backend layout rather than adding an NV12 conversion.
