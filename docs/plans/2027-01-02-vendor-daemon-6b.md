# Rust vendor-daemon Phase 6b — Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Finish the `anyka-sdk` daemon surface and add the `vendor-daemon` binary with all hardware handlers, video/audio push workers, event sound, and lifecycle behavior, then validate it with host gates and on-camera smoke probes while the C daemon remains production.

**Architecture:** Extend `anyka-sdk` with a shared `Vi`, complete day/night sensor modes, a typed ISP control layer over `/dev/isp_char`, and a dynamic `VencService` that shares one VI and adds/removes encoder streams. Build `vendor-daemon-rs/src/main.rs` around the 6a server core, with a backend object table, per-command handlers, a three-slot push manager, a daemon-owned audio chain, and a sound worker. Keep the 6a wire/ring ABI and the C daemon unchanged.

**Tech Stack:** Rust 2024, vendored ARMv5TE/uClibc toolchain, existing `anyka-sdk`, `libc`, `thiserror`; no new external crates. `vendor-daemon-rs` adds a path dependency on `../anyka-sdk` and a binary target named `vendor-daemon`.

**Spec:** [2027-01-02-vendor-daemon-6b-design.md](2027-01-02-vendor-daemon-6b-design.md)

## Global Constraints

- Worktree: `/home/kmk/dev/anyka-dev/.worktrees/vendor-daemon-6b`; branch `feat/vendor-daemon-6b`; base `origin/main` at `cf420e17`. Never touch `/home/kmk/dev/anyka-dev`, the C daemon, `onvif-rust`, or the SD payload.
- Execute Tasks 1-11 only. Stop before Task 12 (parent gates, Claude review, PR, camera probes, closeout). Do not access the camera; the parent runs all hardware probes.
- Environment: from the worktree root run `source ./setenv.sh`, then run cargo from `cross-compile/anyka-sdk` or `cross-compile/vendor-daemon-rs` as appropriate. Host target `x86_64-unknown-linux-gnu`; ARM target `armv5te-unknown-linux-uclibceabi`. Existing 6a `vendor-daemon-rs` has 71 tests; `anyka-sdk` has 262 tests. Keep both suites green.
- ARM executable builds: set `CC=$ANYKA_TOOLCHAIN_BIN/arm-unknown-linux-uclibcgnueabi-gcc`; link examples/binaries with `CARGO_TARGET_ARMV5TE_UNKNOWN_LINUX_UCLIBCEABI_LINKER=$ANYKA_TOOLCHAIN_BIN/clang-wrapper.sh`, `SYSROOT_armv5te_unknown_linux_uclibceabi="$(dirname "$ANYKA_TOOLCHAIN_BIN")/arm-unknown-linux-uclibcgnueabi/sysroot"`, `CC_armv5te_unknown_linux_uclibceabi=arm-unknown-linux-uclibcgnueabi-gcc`, and `CFLAGS_armv5te_unknown_linux_uclibceabi=--sysroot=$SYSROOT_armv5te_unknown_linux_uclibceabi`. The existing `onvif-rust/.cargo/config.toml` is the reference; do not add untracked config files.
- One commit per task with the message shown. Do not push, open a PR, delete files, create worktrees, or run destructive commands. Leave the worktree clean.
- `unsafe` is permitted only in existing `anyka-sdk/src/sys/**`, `vendor-daemon-rs/src/ring.rs`, and `vendor-daemon-rs/src/sys.rs` and its new signal/exit/time helpers; every block needs a `// SAFETY:` comment. No new `unsafe` in handlers, backend, push, sound, or logging. No `unwrap`/`expect` in production paths. All public items have rustdoc.
- Only `libc` and `thiserror` as direct dependencies of `vendor-daemon-rs`; add the local `anyka-sdk` path dependency. No `tracing`/`log` crates, no vendor FFI, no `libplat_*`, `libmpi_*`, `libakstreamenc`, `libakaudiocodec`, or `libakaudiofilter`.
- No wire protocol, ring layout, socket name, log default path, or C daemon changes. Additive core APIs only: `CommandHandler::on_exit`, `Server::run_until`, `Ring::note_*`.
- The 6a ring reset quiescence contract remains: reset only when no other push slot is active; the first push start owns that reset.
- Start every task by writing failing tests. Run the affected tests, fmt, clippy, and rustdoc; rebuild the affected ARM target. Do not claim a pass without running it.

## Review Focus

1. **Shared hardware lifetimes:** a cloned `Vi` must not close capture/ISP while any clone or frame lease is alive; `VencService` shared mode must never call capture on/off; removing a stream must invalidate old `VencStream` handles without invalidating the other stream.
2. **ISP policy vs C:** BLC profile restore, manual-mode tracking after failed writes, MWB read-modify-write preservation, effect value clamping, lum-factor error/zero-average handling, AE attr zero check, and day/night effect reapplication must not silently drive bad registers.
3. **Shutdown ordering:** stop push/audio workers before ring teardown; a wedged worker must not be unmapped or reused; Crash must skip cleanup and exit immediately; CleanShutdown must not join the detached VENC workers on hardware that may be stuck.
4. **Push correctness:** no lost notifications after stale slots, correct I-frame eviction/counters, no video drop-notification for too-large or post-eviction I frames, audio drop until video anchor, main-only heartbeat, and no busy-spin on idle streams.
5. **Protocol edge cases:** short payloads, stale tokens (-2), token kind mismatches, reserved commands, sound path traversal/prefix/NUL/volume clamp, `AUDIO_PLAY` busy vs accepted, and `VENC_SET_RC`/`encode_param` kbps-to-bps conversion.
6. **Resource cleanup:** failed VI open/close, failed VENC add, failed audio start, failed sound spawn, and server bind failure must close/drop partial SDK handles and leave no stale object tokens.

---

### Task 1: Shared VI, sensor modes, and flip/mirror

**Files:** Modify `cross-compile/anyka-sdk/src/vi/mod.rs`; modify `src/vi/tests.rs`; modify `src/isp/config.rs`, `src/isp/config/tests.rs`, `src/isp/mod.rs`; modify `src/sys/isp.rs`; modify `src/sys/isp.rs` tests if present.

**Interfaces:**
- `SensorCfg` retains all parsed subfiles keyed by subfile id 0..=4, while still exposing the existing day config through `SensorCfg::modules()`, `sensor_regs()`, and current `Vi::open` behavior. Keep `SensorCfg::load` public signature; preserve the day-required error rules.
- `impl Clone for Vi`: share capture and ISP state; add a private handle-count token so hardware is closed by the last `Vi` handle, not the first. Existing `ViFrame` lease/close behavior stays. `Vi` remains `Send`.
- `Vi::set_flip_mirror(&mut self, flip: bool, mirror: bool) -> Result<(), ViError>`; extend `IspPort`/`IspDevice` with a flip-mirror ioctl (`AK_ISP_SET_FLIP_MIRROR`, C `isp_flip_mirror_info` two i32s).
- Add a private mode-config accessor used by Task 2's day/night switch; no public mode API yet.

**Tests/steps:**
- [ ] Add failing tests: config parser keeps day and night subfiles, rejects files without day or fewer than two subfiles, and still selects day; a cloned `Vi` with fake ports stays open until the last handle and frame lease drop; `set_flip_mirror(true,false)` sends the expected ioctl payload through a fake `IspPort`.
- [ ] Run `$CARGO test --target x86_64-unknown-linux-gnu -p anyka-sdk` and confirm the new tests fail for missing behavior.
- [ ] Implement the mode storage, `Vi` clone/drop-count logic, and flip/mirror ioctl; update existing tests that assumed a single `Vi` handle or only day config.
- [ ] Run package tests, fmt, clippy, rustdoc, and the ARM release lib build. Commit as `feat(anyka-sdk): share VI and load sensor modes`.

### Task 2: ISP control surface

**Files:** Create `cross-compile/anyka-sdk/src/isp/control.rs` and its tests; modify `src/sys/isp.rs`, `src/isp/mod.rs`, `src/isp/tests.rs`, `src/vi/mod.rs`, `src/vi/tests.rs`.

**Interfaces:**
- Public `isp::IspEffect { Hue, Brightness, Saturation, Contrast, Sharpness, Wdr }` and the `Vi` methods from the design: `set_isp_effect`, `set_day_night_mode`, `set_isp_blc`, `get_isp_blc`, `set_isp_wb_type`, `set_isp_mwb_gains`, `get_isp_mwb`, `set_isp_power_hz`, `set_isp_style_id`, `isp_ae_luma`, `isp_lum_factor`, `isp_ae_attr`, `isp_awb_stat`, `isp_ae_run_info`.
- `sys::isp` typed ioctl helpers and command constants from `ak_isp_char.h`: effect get/set (YUV effect 66/65), AE attr get/set (81/80), AE run info (82), frame rate get (79), sensor FPS get (123), sharp get/set (38/37), WDR get/set (28/27), BLC get/set (1/2), WB type get/set (84/83), MWB get/set (100/99), AWB stat (89), flip/mirror (121). Use the exact `_IOR`/`_IOW` values; pin them in tests against the header.
- Raw response sizes: BLC attr 182, MWB attr 12, AE attr 204, AE run info 36, AWB stat 196 internal; public raw getters return the C bytes (AWB stat returns `[i32; 10]`). `set_isp_style_id` writes one byte to `/etc/jffs2/styleId` through a private path-injectable helper; tests use a temp path.
- Extend the ISP port trait with the new operations so `IspSession` can keep per-session effect offsets, Sharp/WDR caches, BLC profile/manual state, default AE exposure step/time-min, and power Hz. Port policy from `isp_basic.c`/`ak_vpss_effect.c`; do not call vendor functions.
- `set_day_night_mode` applies subfile 1/0 modules except MISC, invalidates/reloads Sharp/WDR caches, and re-applies stored hue/brightness/saturation/contrast/sharp offsets after the module writes. `set_isp_effect` validates -50..=50. `set_isp_blc` validates 0..=100 and only flips manual state after a successful write. `set_isp_wb_type` accepts 0/1. `set_isp_mwb_gains` preserves the other MWB fields. `isp_ae_attr` rejects an unpopulated `a_gain_max == 0`. `isp_lum_factor` returns an error for non-positive raw factor and applies the C `raw * 40 / avg` with `avg=0 -> 40`; `isp_awb_stat` extracts `total_cnt[10]`.

**Tests/steps:**
- [ ] Add failing fake-port tests for every validation/clamp/state case, exact ioctl command/payload sizes, raw getter lengths, BLC profile/manual restore, MWB preservation, lum-factor formula and failure, AE attr zero rejection, AWB total extraction, style-id temp write, and day/night effect reapplication.
- [ ] Implement sys ioctl helpers, control state, and `Vi` methods; run the focused tests until green.
- [ ] Run package tests, fmt, clippy, rustdoc, ARM lib build. Commit as `feat(anyka-sdk): add daemon ISP controls`.

### Task 3: Dynamic shared `VencService`

**Files:** Modify `cross-compile/anyka-sdk/src/venc/service.rs`, `src/venc/service/tests.rs`; keep `src/venc/mod.rs` exports; update `examples/venc_probe.rs` only if needed for compilation.

**Interfaces:**
- Add `VencService::start_shared(vi: Vi, pool: IonPool, specs: Vec<EncoderSpec>)`, `add_encoder(&mut self, spec: EncoderSpec) -> Result<VencStream, VencError>`, `remove_encoder(&mut self, id: EncoderId) -> Result<(), VencError>`, and `detach(self)`. Keep `VencService::start` and existing `VencStream` methods unchanged.
- `start_shared` uses caller-managed capture: `ViSource` must not call `capture_on`/`capture_off`; `CaptureInactive` on `get_frame` maps to an idle poll rather than a fatal worker error. Existing managed `start` still controls capture for probes.
- `add_encoder` creates a backend session/output and a new stream id; `remove_encoder` retires it so old handles return `StreamClosed`, frees its backend session/output, and does not disturb other streams. Limits are bounded by the existing queues; no new dependency.
- `detach` signals worker shutdown and drops join handles without joining; it is only for the daemon's process-exit path after push workers stop. Add `start_shared_with_parts` under `#[cfg(test)]` for fake source/backend tests.

**Tests/steps:**
- [ ] Add failing fake-tests: shared start never calls capture on/off, add/remove leaves the other stream encoding, removed handles return `StreamClosed`, stream ids/control routing remain valid, encoder removal frees backend sessions, and `start` still manages capture.
- [ ] Implement dynamic add/remove control handling in the encode worker and shared capture mode in `ViSource`; run focused tests.
- [ ] Run package tests, fmt, clippy, rustdoc, ARM release lib/example build. Commit as `feat(anyka-sdk): support dynamic shared VENC streams`.

### Task 4: Server exit hook, binary scaffold, logging, signals

**Files:** Modify `cross-compile/vendor-daemon-rs/Cargo.toml`, `src/server.rs`, `src/server/tests.rs`, `src/sys.rs`, `src/lib.rs`; create `src/main.rs`, `src/logging.rs`.

**Interfaces:**
- Add `fn on_exit(&mut self, ctx: &CommandContext, exit: ServerExit) {}` to `CommandHandler`; call it after the poll loop and before `Server::cleanup`. Add `Server::run_until(self, handler: H, shutdown: &std::sync::atomic::AtomicBool) -> ServerExit`; existing `run` uses a never-set flag. The flag is checked before and after the bounded poll wait; signal-triggered exits return `CleanShutdown`.
- Add `sys::signals::{install, shutdown_flag}` (SIGINT/SIGTERM/SIGHUP set the flag; second signal calls `sys::exit_now(128+sig)`; SIGPIPE ignored), a safe `sys::exit_now(code) -> !` wrapper, and a small local-time helper for log timestamps, all in `sys.rs` with SAFETY comments.
- Add `vendor-daemon` binary target (`[[bin]] name = "vendor-daemon"`) and `anyka-sdk = { path = "../anyka-sdk" }`. `main.rs` initializes logging/signals, uses default `ServerConfig`, a temporary `NoopHandler` (replaced in Task 5), and `Server::run_until`; logs bind errors and exits 1; clean return 0.
- `logging.rs`: `VENDOR_DAEMON_LOG_FILE` (default `/mnt/logs/vendor_daemon.log`), `VENDOR_DAEMON_LOG_LEVEL` (trace/debug/info/warn/error; default info), append mode 0644, timestamp/level/message lines, stderr fallback. No stdout/stderr redirection. Return 0/clean tests; no new crates.

**Tests/steps:**
- [ ] Add failing tests: `on_exit` runs exactly once before cleanup, `run_until` returns `CleanShutdown` when the flag is set, `on_exit` sees the right exit kind, and logging parses levels/paths and formats lines.
- [ ] Implement the hook/run_until and sys signal helpers; add minimal binary/logging module and host tests.
- [ ] Run `vendor-daemon-rs` tests, clippy, fmt, rustdoc, and ARM build of `--bin vendor-daemon`; verify the binary has only libc/libgcc runtime dependencies. Commit as `feat(vendor-daemon-rs): add daemon binary lifecycle and logging`.

### Task 5: Backend object table and VI handlers

**Files:** Create `cross-compile/vendor-daemon-rs/src/backend.rs`, `src/handlers/mod.rs`, `src/handlers/decode.rs`, `src/handlers/vi.rs`; modify `src/main.rs`, `src/lib.rs`; add tests beside modules.

**Interfaces:**
- `Backend` owns `ObjectTable<BackendObject>` (epoch from `ctx.ring.header().epoch`), `Option<SensorCfg>`, `Option<IonPool>`, `Option<Osd>`, `Option<VencService>`, `Option<u64>` live VI token, push manager (Task 7), sound player (Task 10), and a last-error cell. `Backend::new(ctx)` is hardware-free; `impl CommandHandler for Backend` dispatches known commands; `on_exit` calls `sys::exit_now(1)` on `Crash`, and stops workers on clean exit (expanded in later tasks).
- `BackendObject::{Vi(Vi), Venc(VencSpec), Stream(Arc<VencStream>), Ai(AiToken), Aenc(AencToken)}`; token resolution failures map to `VD_STATUS_STALE_EPOCH` except `OSD_INIT` and `OSD_SET_RECT`, which map to `STATUS_ERROR`. `GET_ERROR_NO`/`GET_ERROR_STR` use the last-error cell: a 4-byte i32 and a NUL-terminated message (including the terminator).
- `decode.rs` helpers read little-endian `u16/u32/i32/u64`, validate lengths, and reject short payloads with `STATUS_ERROR`. `vi.rs` implements match/open/close/sensor resolution/channel attr/capture on/off/flip mirror: `VI_MATCH_SENSOR` takes variable path bytes (copy at most 511 and NUL-terminate like C); `VI_OPEN` takes a 4-byte i32 `VIDEO_DEV0`; close/resolution/capture commands take an 8-byte token; `VI_SET_CHANNEL_ATTR` is 56 bytes (8-byte token + 12 i32s); `VI_SET_FLIP_MIRROR` is 10 bytes (8-byte token + flip + mirror). Resolve tokens with stale-epoch errors, reply `[width,height,0,0]` for resolution, and have `VI_CLOSE` stop OSD/VENC/push state before closing.
- `VI_MATCH_SENSOR` loads/stores `SensorCfg`; `VI_OPEN` creates an IonPool if absent and stores a cloned `Vi`/token; `VI_SET_CHANNEL_ATTR` parses 12 i32s into checked `ChannelAttr`; `VI_GET_SENSOR_RESOLUTION` uses `Vi::sensor_resolution`.

**Tests/steps:**
- [ ] Add failing pure tests for payload decoding, short/negative/overflow handling, token stale/error mapping, VI command response encoding, and Backend registration with a temp ring; add tests that a second `Vi` clone does not close the first.
- [ ] Implement `Backend` core, object table wiring, decode helpers, and VI handlers; wire `main.rs` to `Backend`. Tests that require hardware stay for Task 12.
- [ ] Run `vendor-daemon-rs` tests, fmt, clippy, rustdoc, ARM build. Commit as `feat(vendor-daemon-rs): add backend state and VI handlers`.

### Task 6: Non-push VENC handlers and stream/service wiring

**Files:** Create `src/handlers/venc.rs`; modify `src/handlers/mod.rs`, `src/backend.rs`; add tests.

**Interfaces:**
- `VENC_SET_CFG_PATH` is OK no-op. `VENC_OPEN` validates 48-byte `encode_param`, maps it to `EncoderSpec` using `bps * 1000`, `minqp/maxqp` -> `qp_min/qp_max`, fps/gop, `use_chn` 0/1, CBR/VBR, H.264-only output, and `ConstrainedBaseline` profile; `enc_grp` is accepted but ignored (one group per channel). Stores a `VencSpec` token only. Reject short/invalid values (zero dimensions, bad channel/type, non-H264).
- `VENC_REQUEST_STREAM` token checks VI/VENC, validates geometry against the VI's configured channel geometry, and either starts `VencService::start_shared` with the first spec or calls `add_encoder`; stores `Arc<VencStream>` as a STREAM token. `VENC_SET_RC` updates stored spec and, if active, calls `reconfigure` with `bps * 1000`; `VENC_SET_IFRAME` calls `request_intra` if active; `VENC_CANCEL_STREAM` removes STREAM token, removes encoder, and stops/drops the service when no encoders remain; `VENC_CLOSE` removes the VENC token and cancels its active stream first.
- `VENC_START_PUSH`/`VENC_STOP_PUSH` are wired in Task 7; until then they return `STATUS_ERROR` without touching hardware and are covered by Task 7 tests. `VENC_GET_STREAM`/`RELEASE_STREAM` remain core-handled.

**Tests/steps:**
- [ ] Add failing tests for `encode_param` mapping (including kbps->bps), invalid open payloads, capacity/table-full cleanup, stale tokens, and non-push command dispatch with a fake no-hardware backend where possible.
- [ ] Implement the mapping/validation and Backend VENC operations; keep hardware-open calls behind `VencService` only on REQUEST_STREAM. Run tests.
- [ ] Run gates and ARM build. Commit as `feat(vendor-daemon-rs): add VENC command handlers`.

### Task 7: Video push manager, ring counters, and VENC push commands

**Files:** Create `src/push.rs`; modify `src/ring.rs` (add counter increment methods and tests), `src/backend.rs`, `src/handlers/venc.rs` (start/stop), `src/handlers/mod.rs`; add tests.

**Interfaces:**
- Add `Ring::note_overflow(&mut self)`, `note_eviction(&mut self)`, `note_dropped(&mut self)` using atomic counter increments; tests pin increments/reset and existing behavior.
- Define an internal `VideoPushSource` trait returning a daemon `VideoFrame { data: Vec<u8>, timestamp_ms: u64, sequence: u64, intra: bool }` or timeout/closed/fatal; production adapter wraps `Arc<VencStream>` (`recv_timeout(5 ms)`), tests use a fake source. `PushManager` owns slots main/sub/audio (audio worker added in Task 10), active/join-pending state, a 3 s bounded stop using completion channels, and a shared clock registry.
- Worker policy: reset ring only when no other slot is active; normalize via 6a `VideoClock`; map I/P; ring write with I-frame eviction/counters; notify via `FrameNotifier`; drop notification for non-I overflow with `slot=0,len=0,flags=4` (`VD_NOTIFY_FRAME_DROPPED`); too-large drop without notification; main heartbeat every 300 frames at `/tmp/vd_heartbeat` using standard file APIs with `O_NOFOLLOW|O_NONBLOCK` and a regular-file check; idle 5 ms; warn every 200 empty polls; call `sys::exit_now(1)` at 6000; `StreamClosed` clean exit; fatal errors call `sys::exit_now(1)`. `VENC_START_PUSH` payload `[u64 stream][u32 stream_id]`, idempotent active, refuses join-pending; `VENC_STOP_PUSH` treats payloads under 4 bytes (normally empty) as stop-all, otherwise reads a u32 and rejects invalid/unknown ids; audio id 2 stops the audio slot (Task 10 adds chain teardown).

**Tests/steps:**
- [ ] Add failing tests for ring counter methods, clock/reset/heartbeat/no-data pure helpers, push-manager start/stop/idempotence/join-pending, fake-source ring writes and I-frame eviction notification policy, and stop timeout behavior.
- [ ] Implement `push.rs`, ring counters, and start/stop handlers; ensure worker threads use only bounded waits and no hardware teardown in the server thread.
- [ ] Run gates and ARM build. Commit as `feat(vendor-daemon-rs): add video push workers and heartbeat`.

### Task 8: OSD handlers

**Files:** Create `src/handlers/osd.rs`; modify `src/handlers/mod.rs`, `src/backend.rs`; add tests.

**Interfaces:**
- `OSD_INIT`: 8-byte VI token; bad token -> `STATUS_ERROR`; drop any existing OSD; load `/usr/local/ak_font_16.bin` at size 16 via `Font::load`; open `Osd` with the backend IonPool and a cloned VI; reply four i32s from `channel_dims(Main)` and `channel_dims(Sub)`; failures return `STATUS_ERROR` and leave no partial OSD session.
- `OSD_SET_RECT`: 32 bytes with an 8-byte VI token first; invalid token is `STATUS_ERROR`; validate channel 0..=1 and rect 0..=2 (SDK single canvas per channel); parse signed x/y and unsigned checked w/h; call `Osd::set_rect`; `STATUS_OK`/`STATUS_ERROR`.
- `OSD_DRAW_STR`: 18+2*n bytes; channel 0..=1, rect 0..=2, signed x/y, count 1..=128 and fully present; decode glyphs LE; call `Osd::draw_str` with rect mapped to the channel (single canvas); `OSD_SET_ENABLE`: 12 bytes channel/rect/enable -> `Osd::set_enabled`; `OSD_SET_STYLE`: 16 bytes validate 0..=15 palette and 1..=100 alpha -> `OsdStyle` + `Osd::set_style`. Missing OSD returns `STATUS_ERROR`.

**Tests/steps:**
- [ ] Add failing tests for payload length/range checks, glyph LE decoding/count limits, style bounds, and no-OSD/bad-token responses; hardware OSD behavior is Task 12.
- [ ] Implement the handler module and Backend fields; keep OSD dropped before VI close. Run tests and gates.
- [ ] Commit as `feat(vendor-daemon-rs): add OSD handlers`.

### Task 9: ISP handlers

**Files:** Create `src/handlers/isp.rs`; modify `src/handlers/mod.rs`, `src/backend.rs`; add tests.

**Interfaces:**
- Match the C payload checks: effect, IR, BLC set, WB type, MWB set, power Hz, and style ID require at least 4 bytes (extra ignored); BLC get and MWB get require an empty payload; AE luma, lum factor, AE attr, AWB stat, and AE run info ignore request bytes like C. Resolve the sole live VI object for every ISP command; no VI -> `STATUS_ERROR` (ISP payloads carry no token). Map: brightness/contrast/saturation/sharpness/hue/WDR to `Vi::set_isp_effect` with the corresponding `IspEffect`; IR filter mode nonzero -> `set_day_night_mode(true)`, zero -> day; BLC set/get; WB type 0/1; MWB set `(r_gain,b_gain)` and get; AE luma byte; lum-factor i32; AE attr 204 bytes; AWB stat ten i32s; AE run info 36 bytes; power Hz 50/60; style ID write.
- Validate value bounds before SDK calls (IR mode any i32 per C; BLC 0..100; WB type 0/1; power 50/60; style 0..=2; effect range handled by SDK). Return raw byte payloads from SDK getters unchanged.

**Tests/steps:**
- [ ] Add failing tests for C payload-length rules, value validation, command->effect mapping, no-VI errors, and raw response lengths using a fake backend/VI or pure validators.
- [ ] Implement the handler module; run tests and gates.
- [ ] Commit as `feat(vendor-daemon-rs): add ISP handlers`.

### Task 10: Audio handlers, live audio push, and event sound

**Files:** Create `src/handlers/audio.rs`, `src/sound.rs`, `src/audio_push.rs`; modify `src/handlers/mod.rs`, `src/backend.rs`, `src/push.rs`; add tests.

**Interfaces:**
- `AI_OPEN`: 12 bytes `[u32 rate][u32 bits][u32 channels]`, validate bits=16, rate/channels supported by `AiConfig`, store `AiToken`; `AI_CLOSE` removes it; volume setters are OK no-ops. `AENC_OPEN`: 16 bytes `[u32 rate][u32 channels][u32 bits][i32 type]`, validate via `AacConfig::new`/bits=16 and store `AencToken`; `AENC_SET_ATTR`: 12 bytes `[u64 handle][i32 aac_head]`, store; `AENC_CLOSE` removes. These tokens do not open hardware.
- `AUDIO_START_PUSH`: 12 bytes `[u32 rate][u32 channels][u32 interval_ms]`; validate rate nonzero, channels 1..=2, and interval 10..=200 (reject outside; onvif derives 128/64/21 ms); idempotent active; refuses join-pending. Open `AiConfig::new(rate,channels)` with `frame_interval_ms` and `InputSource::Mic`, start, clear; create `AacEncoder` with `AacConfig::new(rate,channels)` Raw; discard the first 360 ms of PCM samples; then encode and write raw AAC frames with `AudioClock` against main's first video timestamp; audio not anchored -> drop; frame type P, stream 2, main-channel notifications; sequence increments per encoded frame; no audio drop notification. Source is a trait for fake tests; production owns `Ai`+`AacEncoder`. Stop/join before stopping AI/AAC; reverse cleanup on startup failure.
- `AUDIO_STOP_PUSH` stops the audio slot and tears down its chain; stop-all, shutdown, and a single `VENC_STOP_PUSH` for id 2 also tear down the chain once the audio worker stops/joins, so no path leaves the ADC/AAC open.
- `AUDIO_PLAY`: parse `[u32 rate][u32 channels][i32 volume][u32 path_len][path]`; require `16+path_len <= req_len`, path_len 1..=256 with the final path byte NUL, absolute, no `/../` or trailing `/..`, prefix `/mnt/anyka_hack/`; stat regular; clamp volume 0..=6; only one sound at a time via an atomic busy guard; busy -> `VD_STATUS_BUSY`; spawn failure clears guard -> `STATUS_ERROR`; accepted -> OK. Worker uses `Ao` with mono input channel=1, `set_speaker(true)`, `set_volume`, `clear_buffer`, 2048-byte chunks -> `i16` -> `write_pcm`, `notice_frame_end`, poll `play_status` to `Finished` with 30 s watchdog, `set_speaker(false)` on every exit, clear busy last; detached thread.

**Tests/steps:**
- [ ] Add failing tests for AI/AENC payload validation, audio start payload validation, 360 ms discard accounting, audio rule mapping (via fake source/clocks), sound parser path/prefix/NUL/volume rules, and busy guard transitions; sound playback itself is Task 12 hardware.
- [ ] Implement audio handlers, audio push source/writer, and sound worker; run tests and gates.
- [ ] Commit as `feat(vendor-daemon-rs): add audio handlers and sound playback`.

### Task 11: SDK `isp_probe` example and probe compatibility

**Files:** Create `cross-compile/anyka-sdk/examples/isp_probe.rs`; update existing probes only if an API change requires it; update `README`/docs only if needed for build instructions.

**Interfaces:**
- `isp_probe <sensor-config> [cycles]` (or the established probe argument convention): load `SensorCfg`, open `IonPool`, open `Vi`, configure 1280x720/640x360, `capture_on`, exercise effect set/clamp, BLC set/get, MWB set/get, WB type, AE luma/lum factor/AE attr/AWB stat/run info, power Hz, style ID (restore? no), flip/mirror, day/night switch and restore day, then clean up; print deterministic one-line results and fail on any SDK error or leak. It must build on ARM and host (no hardware execution on host).
- Existing `vi_probe`, `venc_probe`, `osd_probe`, `audio_probe` must still compile and keep their existing CLI/behavior after Task 1-3 API changes.

**Tests/steps:**
- [ ] Implement the example and update existing probes for any compile changes; run `$CARGO build` for host and ARM examples; run SDK gates. No camera execution in this task; the parent runs it in Task 12.
- [ ] Commit as `feat(anyka-sdk): add daemon surface ISP probe`.

### Task 12: Parent-run verification, reviews, PR, and on-camera probes (do not execute as implementation subagent)

- [ ] Run full host gates in the worktree: `anyka-sdk` tests, `vendor-daemon-rs` tests, fmt, clippy `--all-targets -D warnings`, rustdoc `-D warnings`, ARM release builds for the SDK examples and `--bin vendor-daemon`; inspect `readelf -d` for forbidden vendor libraries.
- [ ] Verify all six design review-focus areas and run the Claude Code whole-branch review; fix Critical/Important findings and rerun gates.
- [ ] Open the 6b PR, resolve reviewer findings, and update the design outcome. Keep the C daemon as production; no SD/slot-B change.
- [ ] Camera probes with C daemon stopped and restored: run `vi_probe`, `venc_probe`, `osd_probe`, `audio_probe`, and `isp_probe`; upload/start `/tmp/vendor-daemon` with compatible log env and manually smoke HELLO/sockets/onvif-rust reattach/health/live paths; stop it and restore the C daemon; verify `/api/diagnostics` healthy. Do not run the 6c parity matrix or 24h soak.
- [ ] Record evidence and close the 6b timeline tree. The implementation plan is retained pending explicit permission to delete it.
