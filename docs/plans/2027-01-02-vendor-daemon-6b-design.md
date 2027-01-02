# Rust vendor-daemon Phase 6b — Design

**Date:** 2027-01-02
**Status:** Proposed (awaiting operator approval)
**Parent plan:** [2026-12-31-anyka-sdk-rust.md](2026-12-31-anyka-sdk-rust.md) (Phase 6)
**Parent design:** [2026-12-31-anyka-sdk-rust-design.md](2026-12-31-anyka-sdk-rust-design.md)
**6a core:** [2027-01-02-vendor-daemon-rs-design.md](2027-01-02-vendor-daemon-rs-design.md)

## Goal

Complete Phase 6b: make the merged `anyka-sdk` sufficient to back the full
daemon surface, then add the `vendor-daemon` binary built from the 6a
`vendor-daemon-rs` library. The binary must speak the existing control protocol
and ring ABI, run all hardware command handlers, own the video/audio push
workers and event-sound playback, preserve the crash-only recovery policy, and
pass on-camera smoke probes while the C daemon remains the rollback.

## Scope and boundaries

6b delivers:

1. **SDK surface:** shared/clonable `Vi`, complete sensor-mode loading
   (day/night), full daemon ISP controls, flip/mirror, and a dynamic
   `VencService` that can share one `Vi` and add/remove encoder streams at
   runtime.
2. **Daemon binary:** `vendor-daemon` target with logging, signals, the
   complete VI/VENC/OSD/ISP/audio handler set, object-token bookkeeping,
   video/audio push workers, event-sound worker, heartbeat, and lifecycle
   teardown.
3. **Probes:** an `isp_probe` SDK example, regression runs of existing SDK
   probes, and a manual on-camera daemon smoke with the C daemon stopped and
   restored.

6b does **not**: change the wire protocol, ring ABI, socket names, log path
default, or C daemon; change `onvif-rust`; deploy a slot-B image or modify the
SD payload; delete C sources; run the full A/B parity matrix; or perform the
24-hour soak. Those belong to 6c. The C daemon remains the production daemon
throughout 6b.

## Pinned C behavior and compatibility oracle

The C daemon remains the oracle. The 6a design already pins the wire, sockets,
lifecycle, ring layout, object tokens, and timestamp rules. 6b additionally
pins:

- `handlers_vi.c`, `handlers_venc.c`, `handlers_osd.c`, `handlers_isp.c`,
  `handlers_audio.c`: exact payload layouts, validation bounds, token replies,
  and response statuses.
- `push.c`: video/audio ring writes, timestamp clocks, I-frame eviction,
  drop notifications, main-stream heartbeat every 300 frames, no-data exit
  after 6000 polls (~30 s), 5 ms idle sleep, and the 3 s join bound.
- `sound.c`/`sound_worker.c`: play request validation, one-at-a-time busy
  handling, 30 s playback watchdog, mono-to-stereo duplication, and the
  low-only `/sys/user-gpio/SPK_PA` policy.
- `main.c`/`log.c`: socket paths, `VENDOR_DAEMON_LOG_FILE` default
  `/mnt/logs/vendor_daemon.log`, `VENDOR_DAEMON_LOG_LEVEL`, signal shutdown,
  and stopping push workers before ring teardown.

### Deliberate deviations

- **H.264 profile:** the C daemon advertises `PROFILE_MAIN`; the validated
  Hantro backend emits Constrained Baseline (`H264Profile::ConstrainedBaseline`).
  `VENC_OPEN` accepts `PROFILE_MAIN`/`PROFILE_HIGH`/`PROFILE_BASE` and maps them
  to the supported Constrained Baseline stream. MJPEG/HEVC output types are
  rejected. This is already the SDK probe behavior and is documented as a 6b
  deviation; full Main profile is not a 6b goal.
- **VENC open workarounds:** the C handler calls `ak_venc_set_check_scene(0)`, `ak_venc_set_method(METHOD_ISIZE_CTRL)`, and reads back `ak_venc_get_gop_len`. Those guard vendor-encoder defaults: scene detection overrides GOP, keyframes grow past the ring slot, and the open-time GOP can be ignored. The Hantro path has no scene-detection override, takes its explicit GOP from the encoder/RC configuration, and sizes output buffers from geometry; it has no equivalent vendor methods to call or read back. The daemon therefore applies the requested `goplen` through the SDK spec and does not perform a runtime GOP readback probe.
- **FPS switching:** the vendor `libplat_vi` FPS-switch thread is not ported.
  VI startup and the day/night switch apply the profile's high frame rate to
  the sensor (the `init_fps_info` equivalent), and `ISP_GET_LUM_FACTOR` uses
  `AK_ISP_GET_AE_RUN_INFO`, `AK_ISP_GET_FRAME_RATE`, and the live sensor FPS to
  choose the high/low exposure limit. Two-level FPS attributes are supported;
  three-level packed attributes are rejected. This matches the steady-state
  formula but not a transient mid-FPS switch.
- **Power-line frequency:** ported with the vendor `isp_set_hz` formula and a
  cached default exposure step/time-min from startup AE attributes; the
  vendor's force-anti-flicker flag is always false.
- **OSD:** the camera ISP supports one composited OSD plane per channel (the C
  wrap drops the silicon rect index). The daemon accepts rects 0..=2 as C does
  but maps them to the SDK's single per-channel canvas; onvif-rust only uses
  rect 0. `OsdStyle` applies to subsequent draws because the SDK bakes palette
  indices into the canvas.
- **AI/AENC handles:** `AI_OPEN`/`AENC_OPEN` return protocol tokens without
  opening a persistent hardware handle. Live audio is owned entirely by
  `AUDIO_START_PUSH` (`Ai` + `AacEncoder`), as the C daemon also owns its own
  chain there. Volume setters are no-ops, matching C. `AENC_SET_ATTR` records
  the requested header mode for the token; it does not alter another session.
- **Logging:** the daemon writes its own structured lines to the compatible
  log path/level environment. It does not redirect stdout/stderr into the log
  or call vendor `ak_print_*` functions because the Rust SDK links no vendor
  logging library.
- **Error numbers:** handlers return `STATUS_OK`/`STATUS_ERROR`/
  `VD_STATUS_STALE_EPOCH`/`VD_STATUS_BUSY`; generic SDK failures become
  `STATUS_ERROR` rather than leaking arbitrary negative SDK return codes.
  `GET_ERROR_NO`/`GET_ERROR_STR` report a daemon-maintained last error.
- **Health of wedged workers:** push workers use a completion channel for a
  bounded 3 s stop. A worker that does not finish is marked `join_pending` and
  refused for reuse; shutdown treats any wedged worker as fatal
  (`sys::exit_now(1)`)
  rather than returning 0 with a skipped ring teardown.
- **Audio chain stop paths:** the C daemon tears down the ADC/AAC chain on
  `AUDIO_STOP_PUSH` and stop-all, but leaves it open on a single
  `VENC_STOP_PUSH` for stream id 2. The Rust daemon tears the chain down on
  every path that stops the audio slot, so a stopped worker never leaves the
  ADC/AAC open.

## SDK design

### Shared `Vi` and sensor modes

`Vi` becomes cheaply cloneable (`impl Clone`) over the same capture/ISP
session. Clones share the current capture state and process-wide VI owner; the
last clone handle is the one that closes hardware (frames still hold the
session until released, preserving the existing deferred-close rule).
`Vi::capture_on`/`capture_off` remain explicit and idempotent.

`SensorCfg::load` keeps all configuration subfiles keyed by subfile id (0..4)
and still exposes the day configuration as the default/current configuration.
`Vi::open` applies subfile 0. A new `Vi::set_day_night_mode(bool night)`
applies subfile 1 (night) or 0 (day): writes every module except MISC, updates
the sharp/WDR caches, and re-applies the stored hue/brightness/saturation/
contrast/sharp offsets, matching `isp_switch_mode`. Sensor registers are only
loaded at startup, as in C. Flip/mirror is a `Vi::set_flip_mirror(bool, bool)`
call through `AK_ISP_SET_FLIP_MIRROR`; the daemon's `VI_SET_FLIP_MIRROR` maps
directly to it.

The SDK remains the only owner of VI/ISP state. The daemon handler owns one
IonPool per VI session and passes clones to `Vi`, `Osd`, and `VencService`.

### ISP control surface

Add `sys::isp` ioctl helpers for the daemon-used `/dev/isp_char` commands using
the `_IOR`/`_IOW` values in `ak_isp_char.h`. Pin the raw wire sizes with tests:
BLC attr 182 bytes, MWB attr 12, AE attr 204, AE run info 36, AWB stat 196.

Add a public `isp::IspEffect` (`Hue`, `Brightness`, `Saturation`, `Contrast`,
`Sharpness`, `Wdr`) and methods on `Vi`:

```rust
impl Vi {
    pub fn set_isp_effect(&mut self, effect: IspEffect, value: i32) -> Result<(), ViError>;
    pub fn set_day_night_mode(&mut self, night: bool) -> Result<(), ViError>;
    pub fn set_isp_blc(&mut self, level: i32) -> Result<(), ViError>;
    pub fn get_isp_blc(&mut self) -> Result<Vec<u8>, ViError>;
    pub fn set_isp_wb_type(&mut self, wb_type: u16) -> Result<(), ViError>;
    pub fn set_isp_mwb_gains(&mut self, r_gain: u16, b_gain: u16) -> Result<(), ViError>;
    pub fn get_isp_mwb(&mut self) -> Result<Vec<u8>, ViError>;
    pub fn set_isp_power_hz(&mut self, hz: i32) -> Result<(), ViError>;
    pub fn set_isp_style_id(&mut self, style_id: i32) -> Result<(), ViError>;
    pub fn isp_ae_luma(&mut self) -> Result<u8, ViError>;
    pub fn isp_lum_factor(&mut self) -> Result<i32, ViError>;
    pub fn isp_ae_attr(&mut self) -> Result<Vec<u8>, ViError>;
    pub fn isp_awb_stat(&mut self) -> Result<[i32; 10], ViError>;
    pub fn isp_ae_run_info(&mut self) -> Result<Vec<u8>, ViError>;
}
```

`get_isp_blc`, `get_isp_mwb`, `isp_ae_attr`, and `isp_ae_run_info` return the
C-layout bytes verbatim so the daemon response stays byte-compatible without
re-serializing vendor structures. The setters port the reference policy from
`isp_basic.c`/`ak_vpss_effect.c`: effect values clamp/validate to -50..=50,
BLC caches the pristine profile and restores it at level 0 with manual-mode
tracking and 0..=100 range checks, WB type accepts 0/1, MWB is a
read-modify-write of the two gains, style id writes `/etc/jffs2/styleId`,
and AE attr rejects the all-zero/unpopulated read (`a_gain_max == 0`).
`isp_lum_factor` implements the C handler's raw-factor/AE-average formula with
the zero-average substitution of 40 and returns an error for a non-positive raw
factor. All hardware access stays behind an extended `IspPort` trait so host
tests use a fake port and pin validation/state transitions.

### Dynamic shared `VencService`

Keep the existing managed `VencService::start(vi, pool, specs)` for probes and
add:

```rust
impl VencService {
    pub fn start_shared(vi: Vi, pool: IonPool, specs: Vec<EncoderSpec>)
        -> Result<(Self, Vec<VencStream>), VencError>;
    pub fn add_encoder(&mut self, spec: EncoderSpec) -> Result<VencStream, VencError>;
    pub fn remove_encoder(&mut self, id: EncoderId) -> Result<(), VencError>;
    pub fn detach(self);
}
```

`start_shared` uses caller-managed capture: its capture worker reads `Vi` frames
without calling `capture_on`/`capture_off`; `CaptureInactive` is an idle poll
and `stop` leaves capture to the VI owner. This lets the daemon keep the
explicit `VI_CAPTURE_ON/OFF` contract while VENC services start, grow, and
shrink underneath it. `add_encoder` creates a new Hantro session/output buffer
and stream handle (control message handled by the encode worker);
`remove_encoder` retires the stream, drops its session/output, and makes
existing `VencStream` handles return `StreamClosed`. `detach` signals workers
and drops join handles without joining, for the binary's clean-exit path (the
kernel reclaims the hardware; no ring access remains because push workers were
already stopped).

`VENC_OPEN` maps `encode_param` into an `EncoderSpec`: wire `bps` is kbps
(onvif-rust sends the configured kbps), so `RcConfig.bitrate = bps * 1000`;
`minqp`/`maxqp` become `qp_min`/`qp_max`; `fps`/`goplen` become `fps_num`/
`gop_len`; `br_mode` selects CBR/VBR and `frame_rc = true`; `use_chn` selects
the channel; `profile` maps to `ConstrainedBaseline`; `enc_out_type` must be
H.264. Geometry and channel are validated when the stream is requested against
the VI's configured channels. VENC objects hold the spec; hardware is opened
lazily on the first `VENC_REQUEST_STREAM`.

## Daemon design

### Binary and lifecycle

`vendor-daemon-rs` gains a binary target named `vendor-daemon` (the installed
name stays compatible). `main.rs` initializes logging and signals, creates the
default `Server`, builds `Backend` from `server.context()`, and runs the server.
No SD payload or service file changes are made in 6b.

Extend the 6a `CommandHandler` trait with an exit hook:

```rust
pub trait CommandHandler {
    fn handle(&mut self, ctx: &CommandContext, command: i32, payload: &[u8]) -> CommandOutcome;
    fn on_exit(&mut self, ctx: &CommandContext, exit: ServerExit) {}
}
```

Add `Server::run_until(self, handler, shutdown: &AtomicBool) -> ServerExit`; the
existing `Server::run` delegates with a never-set flag. The hook runs after the
poll loop ends and before the core's cleanup. On `ServerExit::Crash` the binary
hook calls `sys::exit_now(1)` immediately, preserving the C crash-only behavior
(no ring unmap/unlink, no socket cleanup; `anyka-init` restarts the pair). On
`ServerExit::CleanShutdown` (CMD_SHUTDOWN or SIGINT/SIGTERM/SIGHUP) the hook
stops the three push workers and the audio chain, detaches any live
`VencService` workers, and returns; the core then sets the ring SHUTDOWN flag,
clears frame channels, unlinks sockets, and drops the ring. If a push worker
cannot be joined within 3 s, the hook logs and calls `sys::exit_now(1)`; no ring is
unmapped under a possibly live worker.

Signals are installed in `sys` (unsafe confined there), with SIGINT/SIGTERM/
SIGHUP setting the shared shutdown flag, a second signal calling
`sys::exit_now(128+sig)`, and SIGPIPE ignored. The safe `sys::exit_now`
wrapper is the only process-exit call used outside `sys`; signal handlers and
worker threads call it rather than `libc` directly. `Server::run_until` checks
the flag before and after the bounded poll wait, so shutdown is observed within
~1 s, matching C.

Logging is a small dependency-free module: `VENDOR_DAEMON_LOG_FILE` (default
`/mnt/logs/vendor_daemon.log`), `VENDOR_DAEMON_LOG_LEVEL` (trace/debug/info/
warn/error, default info), append mode 0644, timestamp/level/message lines.
`TZ` is honored through libc localtime; log open failures fall back to stderr.
The daemon does not modify the process stdout/stderr or call vendor SDK
logging. `main` returns 0 after a clean shutdown; bind failure logs and exits 1.

### Backend state and object tokens

`Backend` owns `ObjectTable<BackendObject>` built from the ring epoch, the
loaded `SensorCfg`, an IonPool created on first VI open, the optional OSD
session, the optional `VencService`, the push manager, the sound player, and a
last-error cell. `BackendObject` variants are `Vi(Vi)`, `Venc(VencSpec)`,
`Stream(Arc<VencStream>)`, `Ai(AiToken)`, and `Aenc(AencToken)`. The daemon
tracks the live VI token so ISP/OSD handlers can find the sole VI like C's
`isp_first_vi`. Token resolution failures return `VD_STATUS_STALE_EPOCH` except
`OSD_INIT` and `OSD_SET_RECT`, where C returns `STATUS_ERROR`.

`VI_MATCH_SENSOR` calls `SensorCfg::load` and stores the parsed configuration;
`VI_OPEN` accepts `VIDEO_DEV0`, creates the IonPool if needed, opens/clones `Vi`,
and returns a token. `VI_CLOSE` first stops dependent push/OSD/VENC state, then
removes the OSD and VI tokens so the last VI handle closes hardware. `VI_CLOSE`
is intentionally safer than C if a client closes VI with live streams; normal
onvif teardown already closes them first. `VI_GET_SENSOR_RESOLUTION` returns
`[width, height, 0, 0]` as C does (the C struct is zeroed and only width/height
are filled). `VI_SET_CHANNEL_ATTR` converts 12 i32s to `ChannelAttr` with checked
unsigned widths/heights; `VI_CAPTURE_ON/OFF` and `VI_SET_FLIP_MIRROR` call
`Vi` directly.

`VENC_OPEN` validates/registers a `VencSpec`; `VENC_REQUEST_STREAM` resolves
VI+VENC, starts `VencService::start_shared` with the first spec or calls
`add_encoder` thereafter, and registers the returned stream handle. The
service tracks encoder ids; `VENC_CANCEL_STREAM` removes the stream token, calls
`remove_encoder`, and stops/drops the service when no encoders remain.
`VENC_CLOSE` removes the VENC token and cancels its stream if still active.
`VENC_SET_RC` updates the stored spec and, if active, reconfigures the stream
with `bps * 1000`; `VENC_SET_IFRAME` calls `request_intra` when active and is a
successful no-op otherwise. `VENC_START_PUSH`/`STOP_PUSH` are handled by the
push manager.

`OSD_INIT` loads the fixed font `/usr/local/ak_font_16.bin` at size 16, drops any
existing OSD session, opens `Osd` against the VI, and returns the two channel
dims as four i32s. `OSD_SET_RECT` resolves the 8-byte VI token (invalid token
is `STATUS_ERROR`), validates channel 0..=1 and rect 0..=2, and maps to the
channel canvas; `OSD_DRAW_STR` validates 1..=128 glyphs and bounds
the rect, decodes little-endian glyphs, and calls `draw_str`; `OSD_SET_ENABLE`
maps rect to the channel enable; `OSD_SET_STYLE` validates 0..=15 palette and
1..=100 alpha and calls `set_style`.

All ISP command handlers resolve the sole live VI object and dispatch to the new `Vi`
methods. BLC and MWB commands return the SDK's raw bytes; `ISP_SET_IR_FILTER`
maps nonzero to `set_day_night_mode(true)`; `ISP_GET_AE_LUMA` returns one byte;
`ISP_GET_LUM_FACTOR` returns one i32; `ISP_GET_AWB_STAT` returns ten i32s;
`ISP_AE_GET_RUN_INFO` returns 36 bytes; `ISP_GET_AE_ATTR` returns 204 bytes.
`ISP_SET_STYLE_ID` writes the style file through the SDK; power Hz, hue, WDR,
sharpness, brightness, saturation, and contrast use `set_isp_effect`/
`set_isp_power_hz`. Input payload lengths and ranges are validated before
calling the SDK.

`AI_OPEN` validates rate/channels/16-bit format and returns an `AiToken`;
`AI_CLOSE` removes it; volume setters are OK no-ops. `AENC_OPEN` validates an
AAC-compatible `AacConfig` and returns an `AencToken`; `AENC_SET_ATTR` stores
the requested header mode; `AENC_CLOSE` removes it. `AUDIO_PLAY` parses and
validates the sound request and hands it to the event-sound player; busy returns
`VD_STATUS_BUSY`. The live audio chain is created only by `AUDIO_START_PUSH`.

`CMD_GET_ERROR_NO`/`CMD_GET_ERROR_STR` return the last error number/message
recorded when a handler maps a failed SDK call; success operations do not clear
it. `GET_ERROR_NO` returns a 4-byte i32 and `GET_ERROR_STR` returns a
NUL-terminated message (including the terminator). Unknown commands and
core-handled commands never reach the handler.

### Push workers and ring policy

`PushManager` has three slots (main=0, sub=1, audio=2). A slot records its
worker handle, stop flag, active/join-pending state, and `Arc<VencStream>` for
video. `VENC_START_PUSH` resolves the stream token, validates stream id 0/1,
and starts a worker; `VENC_STOP_PUSH` with a u32 stops one slot, and an empty
payload stops all three. Starting a slot is idempotent while active and refused
while join-pending. The first active push slot resets the ring; subsequent
starts do not. `AUDIO_STOP_PUSH`, stop-all, and a single `VENC_STOP_PUSH` for
stream id 2 also tear down the audio chain.

Video workers use the 6a `VideoClock`: normalize each `EncodedFrame` timestamp,
map `is_intra` to I else P, sequence as u32, write with the ring's existing
ordering under the ring mutex, and notify through `FrameNotifier` (main/sub
channels). On a full ring: an I-frame increments `overflow_count`, calls
`evict_oldest_pframe`, increments `eviction_count` on success, and retries; a
non-I frame increments `overflow_count` and `dropped_count` and sends a
`VD_NOTIFY_FRAME_DROPPED` 20-byte notification. Too-large frames are dropped
without a notification. Main-stream frame counts every 300 are written to
`/tmp/vd_heartbeat` using `O_NOFOLLOW|O_NONBLOCK`, regular-file check, 0644.

No-data policy: a 5 ms receive timeout increments a consecutive counter; at
200 a warning is logged; at 6000 (~30 s) the worker calls `sys::exit_now(1)`
for the crash-only process exit. A normal frame resets the counter. `StreamClosed`
causes a clean worker exit; fatal backend failures exit 1. The ring supports
new `note_overflow`, `note_eviction`, and `note_dropped` counter increments.

Each worker has a timeout-bounded stop (3 s via a completion channel). Stop
sets the flag, waits for completion, then joins; timeout detaches, marks
`join_pending`, and makes reuse/shutdown fail safely. Worker queues are bounded
by the receive timeout; no unbounded join is used in the daemon loop.

Audio push uses `Ai` + `AacEncoder` with the requested rate/channels and frame
interval (10..=200 ms, derived by the client), mic source, cleared buffer,
16-bit PCM, and raw AAC frames. It discards the first 360 ms of samples (the
vendor wrapper's startup policy), then encodes and writes audio as stream 2
with `AudioClock` against the main stream's first timestamp; frames are dropped
until video is anchored. Audio ring writes use frame type P and notify on the
main frame channel. Audio frames are not given drop notifications (matching C).
`AUDIO_STOP_PUSH` stops/joins the thread before stopping AI/AAC; startup failure
cleans up in reverse order.

### Event-sound worker

`AUDIO_PLAY` parses: `u32 rate`, `u32 channels`, `i32 volume`, `u32 path_len`,
and a NUL-terminated path; rate nonzero, path length 1..=256, path absolute,
no `..`, prefix `/mnt/anyka_hack/`, and stat regular. Volume clamps to 0..=6.
A single `AtomicBool` busy guard is claimed before spawning; a second request
returns `VD_STATUS_BUSY`; spawn failure clears the guard. The worker opens
`AoConfig::new(rate, 1)` (the wire clips are mono s16le), enables the speaker
first, sets volume and clears the buffer, then reads at most 2048-byte chunks,
converts little-endian samples into `i16`, calls `write_pcm`, announces frame
end, and drains until `Finished` with a 30 s watchdog. It disables the speaker
on every exit path and clears the busy flag last. Path validation and busy
logic are host-tested; playback uses the same low-only SPK_PA policy as the
audio phase.

## Validation

### Host gates

- `anyka-sdk`: all existing tests plus new tests for shared VI/drop order,
  day/night config selection, ISP validation/effects/lum factor with a fake
  port, and dynamic VencService add/remove/detach with fake source/backend.
- `vendor-daemon-rs`: existing 71 core tests plus server `on_exit`/`run_until`
  tests, push-manager tests with fake frame/audio sources and a temp ring,
  sound/payload parser tests, and handler payload/token/error tests.
- `$CARGO fmt --check`, clippy `--all-targets -D warnings`, rustdoc
  `-D warnings`, and ARM release builds for `anyka-sdk` and the `vendor-daemon`
  binary. `readelf -d` on the binary must show no `libplat_*`, `libmpi_*`,
  `libakstreamenc`, `libakaudiocodec`, or `libakaudiofilter`.

### On-camera probes

- Build/upload/run the new `isp_probe` example with the C daemon stopped:
  open VI, exercise effect/clamp, BLC/MWB, WB type, AE luma/lum factor/AE attr/
  AWB stat/run info, style-id write, flip/mirror, and day/night switch; record
  exit and outputs; restore the daemon.
- Re-run existing `vi_probe`, `venc_probe`, `osd_probe`, and `audio_probe`
  after the shared/dynamic API changes.
- Manual daemon smoke: stop C daemon with the supervisor, upload the new
  binary to `/tmp`, start it with the compatible log/level env, verify all three
  sockets and `HELLO`; let onvif-rust reattach and check `/api/diagnostics` is
  healthy and a live stream/audio/OSD/imaging path works; stop the new binary
  and restore the C daemon. This is a smoke, not the 6c A/B/soak.

### Out of scope for 6b

Slot-B deployment, full ONVIF/RTSP/FLV/audio/OSD/imaging parity matrix, 24-hour
soak, C-source removal, and any `onvif-rust` or SD-payload change.

## Implementation outcome

Implemented on branch `feat/vendor-daemon-6b`. The C daemon remains the
production daemon; no SD payload, C source, or onvif-rust change is part of
this work. The implementation plan
`docs/plans/2027-01-02-vendor-daemon-6b.md` is retained pending explicit
permission to delete it.

### Final gates

- `anyka-sdk`: **327 tests passed**; `cargo fmt --check`, clippy
  `--all-targets -D warnings`, rustdoc `-D warnings`, host examples, and ARM
  release lib + examples all pass.
- `vendor-daemon-rs`: **188 tests passed**; fmt, clippy, rustdoc, and the ARM
  release binary all pass.
- Both ARM ELFs have only `libgcc_s.so.1` and `libc.so.0` in `NEEDED`.
  Camera-usable executables must be linked with
  `-Wl,--dynamic-linker=/mnt/anyka_hack/lib/ld-uClibc.so.1`,
  `-Wl,--disable-new-dtags,-rpath,/mnt/anyka_hack/lib:/mnt/anyka_hack/onvif/lib`,
  and `-Wl,--hash-style=both` (plus the existing non-PIE flags). A plain target
  build emits `/lib/ld-linux.so.3`, which the camera does not have; record this
  in the 6c deployment build. Both final camera binaries report the uClibc
  interpreter and RPATH verifiably with `readelf`.

### Camera validation (2027-01-02, 192.168.2.198)

The C daemon was stopped for the probes and restored afterward. Evidence is
kept in the worktree's ignored `.superpowers/sdd/2027-01-02-vendor-daemon-6b/`
directory (probe logs, daemon start/stop logs, diagnostics JSON).

- `vi_probe /data/sensor 25 1`: passed; 25 main/sub frames, ION free and
  capacity restored to 25165824.
- `venc_probe --vi /data/sensor /tmp/vd6b-venc 1 25`: passed; 25 main and 25
  sub frames, 0 drops, ION restored. Output was written under `/tmp` for this
  pre-reboot run and was cleared by a later reboot.
- `osd_probe /data/sensor /mnt/anyka_hack/vd6b-evidence/vd6b-osd 25`: passed;
  main/sub canvases, on/update/off/reenable frames written to SD, ION restored.
  An earlier attempt writing raw frames to `/tmp` on the 36 MB camera caused a
  reboot from RAM pressure; rerunning with SD output resolved it.
- `audio_probe`: capture at 8000 and 16000 Hz passed (15 and 27 frames); play
  `ok.raw` passed (expected 2043 ms, elapsed 2118 ms, `FINISHED`); 3-cycle
  stress passed (fd 4 to 4, RSS 452 to 516 kB).
- `isp_probe /data/sensor 1`: initially failed at the luminance-factor step
  with `current fps matches no configured level`. The camera profiles use
  two-level FPS (day 15/15, night 10/10), and the SDK had never applied the
  profile's high rate to the sensor. Added `AK_ISP_SET_SENSOR_FPS` and an
  `init_fps` step at VI startup and after a day/night switch; the final
  `isp_probe` passed: effects/clamp, BLC restore, MWB gains preserved, WB type
  round-trip, `lum_factor=249`, AE/AWB/run-info reads, flip/mirror, and
  day/night. Style-id write was skipped because `/etc/jffs2/styleId` is absent
  on this camera.
- Rust daemon smoke: started from `/tmp` with the C daemon disabled and
  onvif-rust started fresh against it. All three sockets and the 2,097,216-byte
  ring were present; `HELLO` returned `status=0`, `len=8`, epoch
  `1090818365`, shm version `4`. Diagnostics reported `status: healthy`,
  `degraded_services: []`, and a fresh `stream_frame_age_ms`. Main RTSP
  returned H.264 1280x720 plus AAC, sub RTSP returned H.264 640x360, and both
  decoded with ffmpeg. Audio push exited with `frames_pushed=1254`.
- Clean shutdown: an earlier SIGTERM attempt hung in the driver because
  `Backend` dropped `objects` (the last `Vi`, stopping capture) before its
  separate `osd` field, so `Osd::drop` issued ISP disable ioctls after capture
  stopped. Dropping `osd` first in the clean-exit hook fixed it; the retest
  logged `vendor-daemon exiting cleanly`, removed all three sockets and the
  ring, and exited without a reboot. A short `HELLO` client disconnect also
  exited the daemon, which is the intended crash-only rule and matches C.
- Production restore: C `vendor-daemon` and onvif-rust were re-enabled and
  the camera rebooted to clear transient `/tmp` test state. After boot both
  services auto-started from the restored supervisor config; `/api/diagnostics`
  was HTTP 200 with `status: healthy` and `degraded_services: []`, and
  `/tmp/vd_heartbeat` advanced 600 -> 900 in 10 s. A stale heartbeat left by a
  manual daemon swap can otherwise trigger the supervisor's video-liveness
  ladder; 6c should pair restarts or reset this runtime state.

### Corrections found on hardware

- **Sensor FPS initialization:** `isp::control::init_fps` reads
  `AK_ISP_GET_FRAME_RATE`, validates the vendor two-level limits, and writes
  `AK_ISP_SET_SENSOR_FPS` with the high rate at startup and after a day/night
  switch. Three-level packed FPS attributes are rejected; the shipped camera
  uses two levels. This makes `ISP_GET_LUM_FACTOR` and the power-line step
  calculation see the live sensor FPS; `set_exptimemax_by_curfps` and
  `load_def_awb_step` remain unported along with the vendor FPS thread.
- **OSD shutdown order:** `Backend::on_exit` now drops `osd` before stopping
  push workers and detaching VENC, so OSD disable runs while capture is still
  active.

### Review fixes after camera validation

A GitHub Copilot review identified eight issues; all were fixed and covered by
the final host gates:

- `VencService` now dequeues controls under the state lock and executes backend
  operations outside it, so `create_session` cannot block `add_encoder`'s timeout
  cleanup. A regression test keeps session creation blocked and verifies the
  timeout returns while the create is still pending.
- `VI_CAPTURE_OFF` drops the OSD session before stopping capture, so normal
  onvif teardown cannot hit the post-capture ISP disable hang.
- `isp_probe` marks the night attempt before switching, so cleanup attempts the
  day restore after a partial switch failure.
- Hue, saturation, brightness, and contrast commit their cached offsets only
  after the driver write succeeds; four failed-write/retry tests pin this.
- A day/night switch invalidates the cached BLC profile/manual state after the
  new BLC module is written; a regression test confirms a later level-0 call
  caches the new profile instead of restoring the old mode's profile.
- The capture worker paces an immediate `Ok(None)` poll by the remaining poll
  interval, preventing busy-spin while shared capture is inactive; a test uses
  an immediately idle source and checks the poll count.
- The clean-shutdown and active-slot idempotence tests now use a source that
  stays alive until stopped, removing scheduler-dependent outcomes.

Final post-review camera rerun on the rebuilt ARM binaries passed:
`venc_probe` (25 main and 25 sub frames, 0 drops, ION restored) and
`isp_probe` (`lum_factor=249`) both succeeded. A fresh Rust daemon/onvif pair
reported `status: healthy`, `degraded_services: []`, decoded main (H.264 720p
+ AAC) and sub (H.264 360p) streams, pushed 313 audio frames, and exited
cleanly on SIGTERM with sockets and ring removed. Production then returned to
the C daemon as described above.
