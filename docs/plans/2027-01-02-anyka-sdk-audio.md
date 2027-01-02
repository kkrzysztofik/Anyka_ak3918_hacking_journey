# Anyka SDK Audio Input, Output, and AAC Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Add direct `/dev/akpcm_cdev*` PCM capture and playback to `anyka-sdk`, reuse the fixed-point AAC-LC encoder, and ship an on-camera probe that proves live AAC decode, event-clip playback, and clean repeated sessions.

**Architecture:** `sys::pcm` owns the raw ioctl ABI and a `PcmPort` trait over an open device. `audio::ai::Ai` pulls full driver periods, buffers partial frames, and applies the vendor timestamp rule; `audio::ao::Ao` lazily configures the DAC, converts input PCM to stereo, and runs the vendor play-status state machine. `examples/audio_probe.rs` composes these with the existing `audio::aac::AacEncoder`.

**Tech Stack:** Rust 2024, vendored Anyka Rust toolchain, `libc` ioctls, existing vendored fixed-point `vo-aacenc` via `audio::aac`, `thiserror`. No new dependencies.

**Spec:** [2027-01-02-anyka-sdk-audio-design.md](2027-01-02-anyka-sdk-audio-design.md)

## Global Constraints

- Work only in `/home/kmk/dev/anyka-dev/.worktrees/anyka-sdk-audio`, branch `feat/anyka-sdk-audio`, base `origin/main` at `338797d1`. Never touch the main checkout's unrelated changes.
- Execute Tasks 1-4 only. Stop before Task 5: the parent runs hardware validation, Claude review, PR handling, and closeout.
- Use the vendored toolchain: `source ./setenv.sh` from the worktree root, then `cd cross-compile/onvif-rust` (so the generated `.cargo/config.toml` applies). All host commands use `--target x86_64-unknown-linux-gnu`; the ARM target is `armv5te-unknown-linux-uclibceabi`.
- If the ignored worktree toolchain or patch tree is missing, the parent prepares it with the main checkout's `toolchain` symlink and `cross-compile/patches/setup.sh`; do not download or replace tools. Ask the parent if a gate cannot run.
- One commit per task. Commit only that task's files. Do not push, open a PR, touch the camera, create worktrees, or delete/overwrite unrelated files.
- New production code keeps `unsafe` only in `src/sys/pcm.rs` (existing `audio::aac` FFI is untouched), with a `// SAFETY:` comment on every unsafe block. No `unwrap`/`expect` in production paths. Public items have rustdoc; run rustdoc with warnings denied.
- Fixed hardware settings: AI period 2048 bytes, 16 periods, threshold 2048; AO period 4096 bytes, 12 periods, threshold 4096; 16-bit interleaved PCM. Always stereo on the AO driver; AI captures mono and duplicates for a stereo request.
- Never open filters/resampling/AEC/NR/AGC/ASLC/EQ. Do not link `libplat_ai`, `libplat_ao`, `libmpi_aenc`, or `libakaudiofilter`. No new crate dependencies.
- Keep exact public names and signatures below. Report any deviation, test count, commit id, and gate result; the parent treats the report as a claim and reruns everything.

Baseline after worktree setup: `$CARGO test --target x86_64-unknown-linux-gnu -p anyka-sdk` passed 217 tests before any code change.

## Review Focus

1. Frame sizes that do not divide the 2048-byte driver period (for example 1600 bytes at 8 kHz/100 ms): pending bytes must carry without sample loss, and timestamps must subtract the remaining-buffer duration.
2. A stereo AI request against a mono ADC: timestamps/frame sizes stay in mono sample units, while `PcmFrame::data` duplicates every mono sample; a 4-byte aligned mono frame must never be truncated.
3. AO clips below the 4096-byte threshold or an empty/unaligned clip: reject empty/unaligned input, never hang silently, and keep every play-status transition (Ready, DataNotEnough, Playing, Finished) faithful.
4. Repeated open/start/stop/drop and partial `read`/`write` calls: owner guards release after the fd closes, stop/start resets pending data, writes retry partial counts, and no stale queued frames survive.
5. A driver-reported `actual_rate` more than 2% from the requested rate: fail with `RateMismatch` instead of emitting grossly wrong-speed audio; normal clock deviation (the ADC reports 8012 Hz for 8000 Hz and 47348 Hz for 48000 Hz) and a zero/unknown `actual_rate` are accepted.

---

### Task 1: PCM ioctl ABI and `PcmPort` seam

**Files:**
- Create: `cross-compile/anyka-sdk/src/sys/pcm.rs`
- Create: `cross-compile/anyka-sdk/src/sys/pcm/tests.rs`
- Modify: `cross-compile/anyka-sdk/src/sys/mod.rs`

**Interfaces and exact ABI:**
- `#[repr(C)] pub(crate) struct PcmParams { pub rate: u32, pub channels: u32, pub sample_bits: u32, pub period_bytes: u32, pub periods: u32, pub threshold: u32, pub reserved: u32 }` (28 bytes).
- `#[repr(C)] pub(crate) struct PcmFeatures` with 16 `u32` fields in vendor order: `rates, actual_rate, rate_min, rate_max, sample_bits, channels_min, channels_max, period_bytes_min, period_bytes_max, periods_min, periods_max, hp_gain_max, li_gain_max, mic_gain_max, play_dev, cptr_dev` (64 bytes).
- Constants: `AI_DEVICE = "/dev/akpcm_cdev1"`, `AO_DEVICE = "/dev/akpcm_cdev0"`; `IOC_PREPARE = 0x0000_50E0`, `IOC_RESUME = 0x0000_50E1`, `IOC_PAUSE = 0x0000_50E2`, `IOC_RSTBUF = 0x0000_50E3`, `IOC_NOTICE_END = 0x0000_50E9`, `IOC_GETTIMER = 0x8004_50E6`, `IOC_GET_STATUS = 0x8004_50E7`, `IOC_GET_DATA_LENGTH = 0x8004_50E8`, `IOC_GET_FEATS = 0x8040_50F0`, `IOC_SET_PARS = 0x401C_50F2`, `IOC_SET_SOURCES = 0x4004_5010`, `IOC_SET_GAIN = 0x4004_5030`, `IOC_SET_DEV = 0x4004_5070`, `IOC_SET_SPEAKER = 0x4004_5081`.
- `#[derive(Debug, Clone, Copy, PartialEq, Eq)] pub(crate) enum PcmAccess { Read, Write }`.
- `pub(crate) struct DevPcm { file: File }`; `impl DevPcm { pub(crate) fn open(path: &str, access: PcmAccess) -> io::Result<Self> }`. Use `OpenOptions` with read-only for `Read`, write-only for `Write`, and `.custom_flags(libc::O_CLOEXEC)`. No `O_NONBLOCK`.
- `pub(crate) trait PcmPort: Send` with exactly these methods: `pause`, `prepare`, `reset`, `notice_end` (each `(&mut self) -> io::Result<()>`); `resume(&mut self, flags: Option<i32>) -> io::Result<()>`; `set_params(&mut self, params: &PcmParams) -> io::Result<()>`; `get_features(&mut self) -> io::Result<PcmFeatures>`; `set_sources(&mut self, source: i32) -> io::Result<()>`; `set_gain(&mut self, gain: i32) -> io::Result<()>`; `set_device(&mut self, device: i32) -> io::Result<()>`; `set_speaker(&mut self, enable: bool) -> io::Result<()>`; `data_length(&mut self) -> io::Result<u64>`; `timer(&mut self) -> io::Result<u64>`; `status(&mut self) -> io::Result<i32>`; `read(&mut self, buf: &mut [u8]) -> io::Result<usize>`; `write(&mut self, buf: &[u8]) -> io::Result<usize>`.
- `impl PcmPort for DevPcm`.

**Implementation notes:**
- Ioctl requests are `u32` constants cast to `libc::c_ulong`; helpers retry on `EINTR`, return `io::Error::last_os_error()` otherwise.
- `reset` passes NULL. `resume(Some(flags))` passes a pointer to a local `i32` (AI uses `Some(0)`); `resume(None)` passes NULL (AO).
- `get_features` starts from `PcmFeatures::default()` and passes a mutable pointer. `set_params` passes a pointer to the caller's struct.
- `timer` uses a local `u64` buffer (vendor passes `unsigned long long`); `data_length` uses `libc::c_ulong`; `status` uses `i32`. `IOC_GET_FEATS` is the 64-byte encoding above.
- `read`/`write` call `libc::read`/`libc::write`, retry `EINTR`, and return the count (including 0). Each unsafe call has a `// SAFETY:` comment explaining the live fd and valid buffer/ABI.
- Add `pub(crate) mod pcm;` to `src/sys/mod.rs`. Include `#[cfg(test)] mod tests;` in `pcm.rs` and a module-level `//!` doc with SPDX header.

**Tests (`src/sys/pcm/tests.rs`):**
- `test_pcm_ioctl_constants_match_arm_abi` — assert every constant above.
- `test_pcm_struct_sizes_match_arm_abi` — `size_of::<PcmParams>() == 28`, `size_of::<PcmFeatures>() == 64`.
- `test_dev_pcm_open_missing_device_returns_error` — opening a nonexistent path for both access modes is `Err`.
- `test_dev_pcm_is_send` — `assert_send::<DevPcm>()`.

**Steps:**
- [ ] Add failing tests first (skeleton module/types as needed so they compile and the missing behavior fails).
- [ ] Implement `sys::pcm`; run `$CARGO test --target x86_64-unknown-linux-gnu -p anyka-sdk sys::pcm`.
- [ ] Run the full package host tests, `$CARGO clippy --target x86_64-unknown-linux-gnu -p anyka-sdk --all-targets -- -D warnings`, and `$CARGO fmt`; commit as `feat(anyka-sdk): add PCM ioctl port`.

### Task 2: AI capture

**Files:**
- Create: `cross-compile/anyka-sdk/src/audio/ai.rs`
- Create: `cross-compile/anyka-sdk/src/audio/ai/tests.rs`
- Modify: `cross-compile/anyka-sdk/src/audio/mod.rs`

**Interfaces:**
- In `audio/mod.rs`: `pub mod ai;` and `pub use ai::{Ai, AiConfig, InputSource, PcmFrame};`; define the shared error:
```rust
#[derive(Debug, thiserror::Error)]
pub enum AudioError {
    #[error("audio I/O failed: {0}")]
    Io(#[from] std::io::Error),
    #[error("sample rate {0} Hz is outside the supported 8000..=64000 Hz range")]
    UnsupportedRate(u32),
    #[error("channel count {0} is outside the supported 1..=2 range")]
    UnsupportedChannels(u8),
    #[error("frame interval {0} ms is outside the supported 10..=200 ms range")]
    InvalidFrameInterval(u16),
    #[error("input volume {0} is outside the supported 0..=8 range")]
    InvalidInputVolume(u8),
    #[error("output volume {0} is outside the supported 0..=6 range")]
    InvalidOutputVolume(u8),
    #[error("another audio input is already open")]
    AiAlreadyOpen,
    #[error("another audio output is already open")]
    AoAlreadyOpen,
    #[error("audio capture has not been started")]
    NotRunning,
    #[error("audio hardware runs at {actual} Hz, more than 2% from the requested {requested} Hz")]
    RateMismatch { requested: u32, actual: u32 },
    #[error("timed out waiting for audio capture data")]
    Timeout,
    #[error("PCM buffer is empty or not aligned to the channel count")]
    InvalidPcm,
}
```
- `pub(crate) fn rate_matches(requested: u32, actual: u32) -> bool` in `audio/mod.rs`: true when `actual == 0` or `actual.abs_diff(requested) <= requested / 50` (two percent tolerance for normal clock deviation).
- `#[derive(Debug, Clone, Copy, PartialEq, Eq)] pub enum InputSource { Mic, LineIn }`.
- `#[derive(Debug, Clone, Copy, PartialEq, Eq)] pub struct AiConfig { pub sample_rate: u32, pub channels: u8, pub frame_interval_ms: u16, pub source: InputSource }`; `AiConfig::new(sample_rate, channels)` sets `frame_interval_ms = 100` and `source = InputSource::Mic`.
- `#[derive(Debug, Clone, PartialEq, Eq)] pub struct PcmFrame { pub data: Vec<i16>, pub timestamp_ms: u64 }` (end-of-frame timestamp, vendor semantics).
- `pub struct Ai`; public methods: `open(config: AiConfig) -> Result<Self, AudioError>`, `set_source(&mut self, source: InputSource) -> Result<(), AudioError>`, `set_volume(&mut self, volume: u8) -> Result<(), AudioError>`, `start(&mut self) -> Result<(), AudioError>`, `stop(&mut self) -> Result<(), AudioError>`, `clear_buffer(&mut self) -> Result<(), AudioError>`, `read_frame(&mut self, timeout: Option<Duration>) -> Result<PcmFrame, AudioError>`.
- Private test seam: `fn with_port(port: Box<dyn PcmPort>, config: AiConfig) -> Result<Self, AudioError>` validates the config and claims no process owner. `open` validates, claims `AiOwner`, opens `DevPcm::open(AI_DEVICE, PcmAccess::Read)`, and stores `Some(owner)` last in the struct. `AiOwner::claim() -> Result<Self, AudioError>` maps contention to `AiAlreadyOpen` and releases in `Drop`.

**Implementation notes:**
- Constants: `SAMPLE_BITS = 16`, `PERIOD_BYTES = 2048`, `PERIODS = 16`, `THRESHOLD = 2048`, `SAMPLE_BYTES = 2`, `POLL_INTERVAL = 10 ms`, source values Mic = (sources 2, dev 1), LineIn = (sources 4, dev 2), mute sources = 0, max volume = 8, gain argument = `volume - 1`.
- Validate rate `8000..=64000`, channels `1..=2`, interval `10..=200` in that order. `frame_bytes = (rate as u64 * frame_interval_ms as u64 * 2 / 1000) as usize`, then `+1` if odd. `bytes_to_duration_ms(bytes, rate) = 1000 * bytes / (rate * 2)` using `u64`; zero-rate is impossible after validation.
- `PcmParams` for start: rate = config rate, channels = config channels (vendor behavior), sample_bits = 16, period_bytes = 2048, periods = 16, threshold = 2048, reserved = 0.
- `start`: if already started return `Ok(())`. If unmuted and the route is not fully applied, send `set_sources` then `set_device` and record the applied source; after the source ioctl succeeds, invalidate the cached route so a device failure forces both ioctls on the next attempt. Then `pause`, `set_params`, `prepare`, `get_features`; if `!rate_matches(sample_rate, actual_rate)` return `RateMismatch`; then `pause`, `resume(Some(0))`. On success set `started = true` and clear pending, queue, previous timestamp. Leave `started` false on any error. The resume flags are an `int` zero so AEC/NR/AGC stay off.
- `set_source`: store the desired source. If muted, send nothing. If unmuted and the route is not fully applied, invalidate the cached route before the source ioctl and send source/device; a device failure leaves routing incomplete so a later `set_source`/`start`/volume retry re-sends both. Calling it with the already-applied source sends nothing.
- `set_volume`: reject `>8` with `InvalidInputVolume`. `0` sends `set_sources(0)`, sets muted, and clears the applied-source state. `>0`: if muted, send the desired source then device; if the device ioctl fails, leave muted false and routing incomplete so the next start or volume retry re-sends both; otherwise record the applied source. If not muted but routing is incomplete, re-apply the source/device pair before gain. Then send `set_gain(volume - 1)`. On gain failure the source stays restored.
- `read_frame`: return `NotRunning` if not started. Return a queued frame if present. Loop: if pending has `frame_bytes`, generate frames; otherwise read up to `data_length` only when `data_length >= PERIOD_BYTES` (2048). Read one period using `read` repeatedly, appending each successful read to pending immediately so an error or zero count retains the bytes already read (retry partial counts; a zero count becomes `io::ErrorKind::UnexpectedEof`, wrapped in `AudioError::Io`). When no full period is available, return `Timeout` if `Some(timeout)` has elapsed; otherwise sleep `min(10 ms, remaining timeout)`; `Some(Duration::ZERO)` tries once then times out, `None` waits indefinitely. Keep pending bytes across a timeout and a read error.
- Generating frames: while `pending.len() >= frame_bytes`, query `timer`, let `remaining_after = pending.len() - frame_bytes`, compute `calc = timer.saturating_sub(bytes_to_duration_ms(remaining_after, rate))`, apply the drift rule `if previous exists and 0 < abs(calc.abs_diff(prev).abs_diff(frame_interval_ms)) < 10 then prev + frame_interval_ms else calc`, drain exactly `frame_bytes`, convert little-endian `i16` pairs, duplicate each sample for `channels == 2`, push to the queue, and update `previous_timestamp`. Query the timer once per generated frame, in order.
- `stop`: if not started return `Ok(())`; send `pause`, then set `started = false` and clear pending, queue, and previous timestamp. On pause failure keep started/data. `clear_buffer`: send `reset` then clear pending, queue, and previous timestamp. `Drop`: if started, best-effort `pause` (ignore errors), then fields drop with `_owner` last.
- The struct must be `Send`; implement no manual unsafe `Send`.

**Tests (`src/audio/ai/tests.rs`; use a fake `PcmPort` recording calls and scripted features/data/timer/read sizes):**
- `test_ai_config_rejects_invalid_values` — rates 7999/64001, channels 0/3, intervals 9/201 return the matching `AudioError`.
- `test_ai_frame_bytes_matches_vendor_formula` — 8000/100 -> 1600, 8000/128 -> 2048, 16000/64 -> 2048, 48000/21 -> 2016, and an odd-byte case rounds up to even.
- `test_ai_owner_is_exclusive` — claim, second claim is `AiAlreadyOpen`, drop, reclaim succeeds.
- `test_ai_start_applies_source_and_disables_filters` — start with default Mic emits source 2/device 1, then pause, set_params with the pinned params, prepare, get_features, pause, resume(Some(0)); features `actual_rate = 8000`.
- `test_ai_start_rejects_rate_mismatch` — features `actual_rate = 16000` for a requested 8000 returns `RateMismatch { requested: 8000, actual: 16000 }`, and `read_frame` then returns `NotRunning`.
- `test_ai_start_accepts_clock_deviation` — features `actual_rate = 8012` for a requested 8000 starts successfully.
- `test_ai_zero_read_reports_unexpected_eof` — a 0-byte driver read becomes `AudioError::Io` with `UnexpectedEof` instead of looping forever.
- `test_ai_unmute_device_failure_retries_routing` — a failed device ioctl after unmute leaves routing incomplete, and the next volume retry re-sends source and device before gain.
- `test_ai_read_frame_requires_start` — `NotRunning` before start.
- `test_ai_read_frame_chunks_periods_and_carries_partial_frames` — 8 kHz/100 ms (1600-byte frames) with two 2048-byte periods returns two frames carrying 448/896 bytes; sample data is in order and no samples are lost.
- `test_ai_read_frame_duplicates_mono_for_stereo` — channels=2 produces `[s0, s0, s1, s1, ...]` from mono input while the timer math still uses mono bytes.
- `test_ai_read_frame_retries_partial_reads` — the fake returns small partial reads for one period; the frame is assembled intact.
- `test_ai_read_frame_timeout_preserves_pending` — a frame larger than one period (for example 64 kHz/200 ms) times out after one period with `Timeout`, then completes with the retained period after more data arrives.
- `test_ai_timestamp_uses_remaining_bytes_and_drift_correction` — timer 10000, a 1600-byte frame from a 2048-byte period gives 9972 (`10000 - 28 ms` for 448 remaining bytes at 8 kHz); a 5 ms deviation snaps to `previous + interval`, a 15 ms deviation uses the computed value. Cover no-previous first frame too.
- `test_ai_set_source_handles_mute_and_change` — source changes send only on change; mute suppresses source ioctls; unmute restores the desired source; line-in values 4 and 2.
- `test_ai_set_volume_validates_and_restores_source` — 9 -> `InvalidInputVolume`; 0 mutes; >0 restores if muted then sends gain `volume - 1` (for example volume 8 -> gain 7).
- `test_ai_clear_buffer_discards_queued_frames` — a period producing two frames leaves the second queued; `clear_buffer` sends reset, and a non-blocking read then times out instead of returning the stale frame.
- `test_ai_stop_and_restart` — stop sends pause and makes reads return `NotRunning`; a second stop is a no-op; start reconfigures and reads again.
- `test_ai_is_send` — `assert_send::<Ai>()`.

**Steps:**
- [ ] Write the tests and minimal stubs first; run `$CARGO test --target x86_64-unknown-linux-gnu -p anyka-sdk audio::ai` and observe the failures.
- [ ] Implement `audio::ai` and the shared error; rerun the targeted tests and the full package tests.
- [ ] Run clippy with `--all-targets -- -D warnings` and `$CARGO fmt`; commit as `feat(anyka-sdk): add PCM audio capture`.

### Task 3: AO playback

**Files:**
- Create: `cross-compile/anyka-sdk/src/audio/ao.rs`
- Create: `cross-compile/anyka-sdk/src/audio/ao/tests.rs`
- Modify: `cross-compile/anyka-sdk/src/audio/mod.rs`

**Interfaces:**
- In `audio/mod.rs`: `pub mod ao;` and `pub use ao::{Ao, AoConfig, PlayStatus};`.
- `#[derive(Debug, Clone, Copy, PartialEq, Eq)] pub struct AoConfig { pub sample_rate: u32, pub channels: u8 }`; `AoConfig::new(sample_rate, channels)` sets both fields. Same rate/channel validation as AI (8000..=64000, 1..=2); no frame interval field.
- `#[derive(Debug, Clone, Copy, PartialEq, Eq)] pub enum PlayStatus { Ready, DataNotEnough, Playing, Finished }`.
- `pub struct Ao`; public methods: `open(config: AoConfig) -> Result<Self, AudioError>`, `set_speaker(&mut self, enable: bool) -> Result<(), AudioError>`, `set_volume(&mut self, volume: u8) -> Result<(), AudioError>`, `clear_buffer(&mut self) -> Result<(), AudioError>`, `write_pcm(&mut self, pcm: &[i16]) -> Result<(), AudioError>`, `notice_frame_end(&mut self) -> Result<(), AudioError>`, `play_status(&mut self) -> Result<PlayStatus, AudioError>`.
- Private test seam: `fn with_port(port: Box<dyn PcmPort>, config: AoConfig) -> Result<Self, AudioError>`; `open` validates, claims `AoOwner`, opens `DevPcm::open(AO_DEVICE, PcmAccess::Write)`, and stores `Some(owner)` last. `AoOwner::claim` maps contention to `AoAlreadyOpen`.

**Implementation notes:**
- Constants: driver channels `2`, period_bytes `4096`, periods `12`, threshold/data threshold `4096`, sample_bits `16`; DAC source `4`; play device HP `1`; mute sources `0`; max volume `6`; gain argument `volume - 1`; status poll interval is the caller's choice.
- Lazy `configure()` on the first `write_pcm` only: if not muted, send `set_sources(4)` then `set_device(1)`; then `pause`, `set_params(rate, channels=2, sample_bits=16, period_bytes=4096, periods=12, threshold=4096, reserved=0)`, `prepare`, `get_features`; reject with `RateMismatch` unless `rate_matches(sample_rate, actual_rate)`; set configured only after all steps succeed. A configured handle with incomplete routing re-sends source/device before returning. Muted first write skips the source/device calls but still configures params. Do not call `resume` here.
- `write_pcm`: reject empty slices and slices whose length is not a multiple of the input channel count with `InvalidPcm`. Call `configure()` first. Convert in chunks: mono input up to 1024 samples (4096 stereo bytes), stereo input up to 2048 samples (4096 bytes), emitting little-endian 16-bit samples and duplicating each mono sample into L/R. Loop `port.write` until each chunk is fully written; a zero write is an `io::ErrorKind::WriteZero` error. After each chunk, call `poll_play_status()` and then add that chunk's stereo output bytes to `data_sent`; this keeps the vendor poll-before-count order per chunk and lets a large write start playback before filling the driver ring. If the status poll fails, return the error without adding that chunk's bytes.
- `poll_play_status`: query the driver status (`!= 0` is active). Ready + active: `resume(None)` then Playing. Ready + inactive and `data_sent < 4096`: DataNotEnough. Ready + inactive and `data_sent >= 4096`: stay Ready. Playing + inactive: Finished. Finished or DataNotEnough + active: `resume(None)` then Playing. Other combinations stay unchanged. Return the new state.
- `play_status` is the public wrapper around `poll_play_status`. `set_speaker(enable)` sends `set_speaker(enable)` immediately and keeps no state. `clear_buffer` sends `reset` only; it does not touch status or `data_sent`. `notice_frame_end` sends `notice_end`. `Drop` closes the fd via the port and releases the owner; it does not send speaker or stop ioctls.
- `set_volume`: reject `>6` with `InvalidOutputVolume`; 0 sends `set_sources(0)` and sets muted; >0 if muted sends source 4 then device 1 and clears muted (a device failure leaves routing incomplete so the next write or volume retry re-sends both), then sends gain `volume - 1`. If not muted but routing is incomplete, re-send source/device before gain. On source failure muted stays true; on gain failure the source stays restored.

**Tests (`src/audio/ao/tests.rs`; use a fake `PcmPort` with recorded calls and scripted status/write results):**
- `test_ao_config_rejects_invalid_values` — rates 7999/64001 and channels 0/3.
- `test_ao_owner_is_exclusive` — claim, second claim is `AoAlreadyOpen`, drop, reclaim.
- `test_ao_write_pcm_configures_lazily_and_duplicates_mono` — first mono write emits source 4/device 1, pause, set_params with channels=2 and the AO period/periods/threshold, prepare, get_features, then the duplicated little-endian write and status; a second write does not reconfigure. With inactive status and zero sent bytes the first poll leaves DataNotEnough.
- `test_ao_write_pcm_stereo_passthrough_and_alignment` — stereo input bytes are passed through in order; empty and odd-length stereo input return `InvalidPcm`.
- `test_ao_write_pcm_chunks_output_and_retries_partial_writes` — a long mono input produces multiple write calls, each at most 4096 bytes; a fake returning partial write counts is retried until every byte is written and the output bytes match.
- `test_ao_muted_first_write_skips_source` — `set_volume(0)` records source mute; the first write still configures params but omits source/device and sends the duplicated audio.
- `test_ao_set_volume_mutes_and_restores` — unmuted `set_volume(3)` sends only gain 2; 0 sends source mute; `set_volume(2)` sends source 4, device 1, gain 1; 7 -> `InvalidOutputVolume`.
- `test_ao_controls_send_speaker_reset_and_notice_end` — speaker true/false sends 1/0; `clear_buffer` sends reset; `notice_frame_end` sends notice_end; no state change is required for reset.
- `test_ao_play_status_ready_to_playing` — a fresh handle (Ready) with active driver status calls `resume(None)` and returns Playing.
- `test_ao_play_status_reaches_finished_and_resumes` — after entering Playing, inactive status returns Finished; active status in Finished calls `resume(None)` and returns Playing; the same resume path is covered from DataNotEnough.
- `test_ao_play_status_short_data_not_enough` — Ready + inactive with `data_sent < 4096` returns DataNotEnough; with `data_sent >= 4096` it stays Ready.
- `test_ao_rate_mismatch_fails_before_writing` — features `actual_rate = 16000` for a requested 8000 returns `RateMismatch` and no write occurs; a second attempt still requires configuration (configured stayed false).
- `test_ao_clock_deviation_is_accepted` — features `actual_rate = 8012` for a requested 8000 writes normally.
- `test_ao_write_failure_is_reported` — a fake write error is returned and `data_sent` does not grow.
- `test_ao_zero_write_reports_write_zero` — a 0-byte driver write becomes `AudioError::Io` with `WriteZero` instead of looping forever.
- `test_ao_write_pcm_bounds_mono_chunks` — 3000 mono samples produce exactly 4096/4096/3808-byte writes.
- `test_ao_unmute_device_failure_retries_routing` — a failed device ioctl after unmute leaves routing incomplete, and the next volume retry re-sends source/device before gain.
- `test_ao_is_send` — `assert_send::<Ao>()`.

**Steps:**
- [ ] Write the tests and minimal stubs first; run `$CARGO test --target x86_64-unknown-linux-gnu -p anyka-sdk audio::ao` and observe the failures.
- [ ] Implement `audio::ao`; rerun the targeted tests and the full package tests.
- [ ] Run clippy with `--all-targets -- -D warnings` and `$CARGO fmt`; commit as `feat(anyka-sdk): add PCM audio playback`.

### Task 4: On-camera audio probe

**Files:**
- Create: `cross-compile/anyka-sdk/examples/audio_probe.rs`

**CLI:**
```text
audio_probe capture <rate> <channels> <seconds> <output.aac>
audio_probe play <rate> <channels> <volume> <input.pcm>
audio_probe stress <rate> <channels> <cycles>
```

**Implementation notes:**
- Arguments are positional, parsed without a new dependency. Wrong argument counts or numbers return `io::ErrorKind::InvalidInput` with the usage text; errors are printed by `main` returning `Result<(), Box<dyn Error>>`. Summary lines go to stdout (`println!`), one per result, and include all fields below; this is an example, not production logging.
- `capture`: validate `seconds` in `1..=3600`, then validate via `AacConfig::new(rate, channels)` and set `header_mode = AacHeaderMode::Adts`; `frame_interval_ms = u16::try_from(1024_u64 * 1000 / u64::from(rate))`; also construct `AiConfig::new(rate, channels)` and set that interval. Open `Ai`, `set_source(InputSource::Mic)`, `clear_buffer`, `start`. Loop until `secs` wall-clock elapsed: `read_frame(Some(Duration::from_millis(200)))`; on `AudioError::Timeout` continue; on `Ok(frame)` discard sample frames until the first 360 ms have been dropped, then call `encoder.push_pcm` on any remaining samples and append every packet to the file. After the loop call `ai.stop()` (propagate errors), reject `pcm_samples == 0` with an error, then `encoder.finish()` and append those packets. Track total output frames/bytes, encoded PCM sample count, and time spent inside encoder calls. Print `capture: rate=<r> channels=<c> frames=<n> bytes=<n> pcm_samples=<n> startup_drop_ms=360 encode_ms=<n> path=<path>`.
- `play`: reject channels outside 1..=2, then open the clip; reject files above 4 MiB before allocating, and reject empty, odd, channel-misaligned, or clips yielding less than 4096 stereo output bytes with `InvalidInput`. Chunk the file into 2048-byte pieces and convert each chunk to `i16` little-endian samples. Open `AoConfig::new(rate, channels)` and `Ao`; `set_speaker(true)`, then inside a closure set volume, clear the buffer, enable the amplifier by opening `/sys/user-gpio/SPK_PA` write-only and writing the ASCII byte `0` (`b"0"`), send each chunk with `write_pcm`, call `notice_frame_end`, and poll `play_status()` every 10 ms until `PlayStatus::Finished` with a 30 s watchdog checked while feeding and draining. Attempt `set_speaker(false)` after the closure on every path. Print `play: rate=<r> channels=<c> expected_ms=<n> elapsed_ms=<n> status=FINISHED bytes_out=<stereo bytes> path=<path>` where `expected_ms = sample_frames * 1000 / rate` (`sample_frames = bytes / (2 * channels)`).
- `stress`: parse a positive cycle count. Enable the amplifier once with the same low-only helper. For each cycle: AI open with default 100 ms interval, `set_source(Mic)`, `clear_buffer`, `start`, `read_frame(Some(Duration::from_secs(1)))`, `stop`, drop; a capture timeout is an error. Then AO open with the same rate/channels, `set_speaker(true)`, run volume/clear/tone play/drain inside a closure so `set_speaker(false)` is attempted on every exit path, and drop. Generate 250 ms of 440 Hz tone (same sample on every channel), send in chunks through `write_pcm`, `notice_frame_end`, poll `play_status` every 10 ms until Finished with a 30 s watchdog. Read `/proc/self/fd` entry count and `VmRSS` from `/proc/self/status` before and after; print `stress: done cycles=<n> fd_before=<n> fd_after=<n> rss_before_kb=<n> rss_after_kb=<n>`.
- The probe only uses public `anyka_sdk::audio` APIs (plus `std::fs`, `std::io`, `std::time`). It contains no `unsafe`.

**Verification for this task:**
- `$CARGO fmt`, `$CARGO clippy --target x86_64-unknown-linux-gnu -p anyka-sdk --all-targets -- -D warnings`, `$CARGO test --target x86_64-unknown-linux-gnu -p anyka-sdk`, and `$CARGO build --release -p anyka-sdk --target armv5te-unknown-linux-uclibceabi --lib --examples`.
- Confirm the ARM probe path exists at `cross-compile/target/armv5te-unknown-linux-uclibceabi/release/examples/audio_probe`; do not run hardware validation.
- Commit as `feat(anyka-sdk): add audio capture and playback probe`.

### Task 5: Parent-run camera validation and closeout (do not execute as implementation subagent)

**Preconditions:** Tasks 1-4 committed; parent review, host gates, ARM build, Claude review, and reviewer fixes are complete for the final code. Rebuild the exact final binary; a pre-review binary does not validate post-review changes.

**Files/evidence:**
- Untracked evidence: `.superpowers/sdd/2027-01-02-anyka-sdk-audio/` (logs, hashes, ffprobe/ffmpeg output, readelf output, camera health).
- Update: `docs/plans/2027-01-02-anyka-sdk-audio-design.md` (`## Implementation outcome`).

**Steps:**
- [ ] Build and hash: `source ./setenv.sh`, `cd cross-compile/onvif-rust`, `$CARGO build --release -p anyka-sdk --target armv5te-unknown-linux-uclibceabi --lib --examples`; record `sha256sum` of `../target/armv5te-unknown-linux-uclibceabi/release/examples/audio_probe` (the workspace target directory is `cross-compile/target`).
- [ ] Check dynamic dependencies: `readelf -d` on the probe; no NEEDED entry for `libplat_ai`, `libplat_ao`, `libmpi_aenc`, or `libakaudiofilter`, and no `libakaudiofilter` string/load path.
- [ ] Upload the exact probe to the camera (`192.168.2.198`) using the existing telnet/FTP tooling; make it executable in `/tmp` and verify its hash matches.
- [ ] Stop the vendor daemon using `/tmp/supctl disable vendor-daemon`; verify the vendor-daemon process is gone and its `/tmp/vd-*.sock` sockets are removed. Rebuild/upload the static helper if `/tmp` was lost after a reboot.
- [ ] Capture live AAC with the daemon stopped: run `audio_probe capture 8000 1 4 /tmp/cap8.aac`, `audio_probe capture 16000 1 4 /tmp/cap16.aac`, `audio_probe capture 16000 2 2 /tmp/cap16s.aac`, and `audio_probe capture 48000 2 2 /tmp/cap48s.aac`. The ADC reports 8012 Hz for 8000 and 47348 Hz for 48000, both within the 2% clock tolerance. Copy the files back and host-verify with `ffprobe -v error -show_entries stream=codec_name,profile,sample_rate,channels -of default=nw=1` and `ffmpeg -v error -f aac -i <file> -f null -`. All captures must decode as AAC-LC at the configured rate/channels; record any driver error.
- [ ] Confirm the event clip exists on camera (`/mnt/anyka_hack/onvif/sounds/ok.raw`, 65,388 bytes, 16 kHz mono); upload it from `SD_card_contents/anyka_hack/onvif/sounds/ok.raw` if missing. Run `audio_probe play 16000 1 3 /mnt/anyka_hack/onvif/sounds/ok.raw`; expect exit 0, Finished, and elapsed close to the printed expected ~2043 ms. Record the line and watchdog/error output.
- [ ] Run `audio_probe stress 8000 1 5` (and repeat with 16000 if time allows); record cycle progress, fd counts, and RSS. `fd_after` must not exceed `fd_before` and RSS must not grow each cycle.
- [ ] Restore with `/tmp/supctl enable vendor-daemon`; wait for the three sockets and verify `/api/diagnostics` is healthy with `degraded_services: []` and a fresh stream age.
- [ ] Save all evidence and binary hash under `.superpowers/sdd/2027-01-02-anyka-sdk-audio/`; write the design's `## Implementation outcome` with actual results and deviations; ask the operator before deleting this plan; run final gates after the last code change; commit and push.

**Acceptance:** host tests/fmt/clippy/rustdoc/ARM build pass; no vendor audio libs linked; live 8 kHz and 16 kHz mono AAC decode at configured rate/channels; event clip plays at expected speed; repeated sessions keep fds/RSS stable; vendor daemon restored healthy; design outcome records what actually ran.
