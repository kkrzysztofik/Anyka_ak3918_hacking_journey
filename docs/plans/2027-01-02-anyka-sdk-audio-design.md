# Anyka SDK Audio Input, Output, and AAC — Design

**Date:** 2027-01-02
**Status:** Approved
**Parent plan:** [2026-12-31-anyka-sdk-rust.md](2026-12-31-anyka-sdk-rust.md) (Phase 5)
**Parent design:** [2026-12-31-anyka-sdk-rust-design.md](2026-12-31-anyka-sdk-rust-design.md)

## Goal

Add the Phase 5 audio primitives to `anyka-sdk`: direct `/dev/akpcm_cdev1` (AI)
capture and `/dev/akpcm_cdev0` (AO) playback, plus an on-camera probe that captures
live AAC for `ffmpeg` decoding and plays one event-audio clip. The existing
fixed-point `audio::aac::AacEncoder` stays the AAC-LC encoder. The new path must
not link `libplat_ai`, `libplat_ao`, or `libmpi_aenc`, and must never open
`libakaudiofilter`.

The vendor daemon is not changed in this phase. Phase 6 composes these primitives
into the push worker and event-audio worker.

## What the hardware and daemon use

| Item | Finding |
|---|---|
| AI device | `/dev/akpcm_cdev1`, read-only; hardware ADC is mono; 16-bit samples only |
| AO device | `/dev/akpcm_cdev0`, write-only; DAC is always configured stereo; 16-bit samples only |
| Live audio | 8 kHz or 16 kHz mono AAC-LC; one 1024-sample AAC frame is 128 ms at 8 kHz or 64 ms at 16 kHz |
| Event audio | `sounds/*.raw` are 16 kHz mono s16le (for example `ok.raw`, 65,388 bytes); the daemon duplicates mono to stereo before sending |
| AI volume | 0 mutes the ADC source; 1..=8 sets driver gain `volume - 1` |
| AO volume | 0 mutes the DAC source; 1..=6 sets driver gain `volume - 1` |
| Fixed period buffers | AI: period 2048, 16 periods, threshold 2048. AO: period 4096, 12 periods, threshold 4096 |
| Filters | The shipped wrappers only open `libakaudiofilter` for resampling, AEC/NR/AGC, or ASLC/EQ. The daemon disables them; this design ports no filter path |

The daemon calls `ak_ai_set_frame_interval(1024 * 1000 / rate)` before capture
and configures AAC with the vendor default bitrate. The encoder already handles
partial blocks and ADTS/raw headers in `audio::aac`.

## Direct PCM ioctl ABI

All ioctl numbers below were computed with the vendored ARM compiler from
`include_inner/akpcm.h` on 32-bit ARM. `struct akpcm_pars` is 28 bytes;
`struct akpcm_features` has 16 `u32` fields and is 64 bytes, so `IOC_GET_FEATS`
encodes size `0x40` (not `0x3c`).

| Request | Value | Buffer |
|---|---|---|
| `IOC_PREPARE` | `0x0000_50E0` | none |
| `IOC_RESUME` | `0x0000_50E1` | none (AO) or `int` flags pointer (AI) |
| `IOC_PAUSE` | `0x0000_50E2` | none |
| `IOC_RSTBUF` | `0x0000_50E3` | none (pass NULL) |
| `IOC_NOTICE_END` | `0x0000_50E9` | none |
| `IOC_GETTIMER` | `0x8004_50E6` | `u64` buffer, matching vendor `unsigned long long` usage |
| `IOC_GET_STATUS` | `0x8004_50E7` | `i32` status |
| `IOC_GET_DATA_LENGTH` | `0x8004_50E8` | `unsigned long` (32-bit) |
| `IOC_GET_FEATS` | `0x8040_50F0` | `akpcm_features` (64 bytes) |
| `IOC_SET_PARS` | `0x401C_50F2` | `akpcm_pars` (28 bytes) |
| `IOC_SET_SOURCES` | `0x4004_5010` | `int` |
| `IOC_SET_GAIN` | `0x4004_5030` | `int` |
| `IOC_SET_DEV` | `0x4004_5070` | `int` |
| `IOC_SET_SPEAKER` | `0x4004_5081` | `int` |

Source and device constants: AI microphone is `IOC_SET_SOURCES=SOURCE_ADC_MIC=2`
and `IOC_SET_DEV=AKPCM_CPTRDEV_MIC=1`; line-in is 4 and 2. AO source is
`SOURCE_DAC=4` and `AKPCM_PLAYDEV_HP=1`. Mute sets sources to 0.

`IOC_GETTIMER` is declared with an `unsigned long` size but the vendor always
passes an `unsigned long long` and treats the result as a 64-bit millisecond
timestamp. The port uses a `u64` output buffer. `IOC_RSTBUF` is `_IOC_NONE`; the
vendor AO passes NULL while AI passes a dummy pointer. We pass NULL for both;
hardware validation covers the reset path.

## Approach

1. `sys::pcm` holds the raw ABI types, constants, safe ioctl wrappers over a
   `File`, and the `PcmPort` trait. `unsafe` exists only here.
2. `audio::ai::Ai` owns one AI device and pulls PCM synchronously. It reads the
   driver in full 2048-byte periods, buffers a pending byte slice, and turns it
   into fixed-size frames using the same interval/size formula and timestamp
   drift correction as the vendor capture thread. It does not spawn a thread.
3. `audio::ao::Ao` owns one AO device. The first write lazily configures source,
   device, and format; every write converts interleaved 16-bit input to stereo,
   loops the driver write, and polls the vendor play-status state machine.
4. The probe composes `Ai` with the existing `AacEncoder` (ADTS) and drives
   `Ao` through a clip; a third mode cycles open/start/stop to observe fd and
   RSS stability.

### AI frame and timestamp math

- Driver period reads stay 2048 bytes because that is the period the kernel
  exposes; frame size is `rate * 1 * interval_ms * 2 / 1000`, rounded up to an
  even byte count, matching `calc_size_by_rate` with the hardware mono channel.
- A frame is emitted when the pending buffer holds that many bytes. Leftover
  bytes stay pending for the next frame, so frame sizes that do not divide 2048
  (for example 1600 bytes at 8 kHz and 100 ms) carry correctly.
- Requested channels may be 1 or 2. The driver receives the requested channel
  count as the vendor does; captured data is mono. For a stereo request, each
  mono `i16` is duplicated to two samples in the returned `PcmFrame`.
- Timestamp: the frame timestamp is the device timer minus the duration of the
  bytes still pending after that frame, using the vendor drift rule: when the
  previous timestamp exists and `abs((timer - remaining) - previous - interval)`
  is in 1..10 ms, use `previous + interval`; otherwise use the computed value.
  This returns the end-of-frame timestamp matching `ak_ai_get_frame`.
- The vendor capture thread drops the first 360 ms of samples. That is startup
  policy, not an ioctl requirement, and is not ported into `Ai`; callers feeding
  a live stream or quality check must discard roughly 360 ms of PCM after
  `Ai::start` (as `audio_probe capture` does). `clear_buffer` before `start`
  only removes queued pre-start data and does not remove settling samples.
- Each driver read is appended to the pending byte stream immediately. If a
  read errors or returns zero, bytes already read for the current period remain
  buffered for the next call; a zero read is reported as `UnexpectedEof`.

### AO format and playback status

- The driver is always configured with channels=2 even when the input clip is
  mono. Mono samples are duplicated to stereo; stereo input is passed through.
- Input chunking is bounded: 1024 mono samples or 2048 stereo samples become at
  most 4096 output bytes per write, and partial driver writes are retried.
- The vendor state machine is ported exactly: initial state Ready; driver status
  nonzero in Ready calls `IOC_RESUME` and enters Playing; inactive Ready with
  fewer than 4096 bytes sent enters DataNotEnough; inactive Playing becomes
  Finished; Finished or DataNotEnough with an active driver resumes and becomes
  Playing. `write_pcm` polls status after each internal 4096-byte chunk and only
  then adds that chunk's stereo byte count to the sent total. This keeps the
  vendor poll-before-count order while letting a large write start playback
  before it fills the driver ring. `PlayStatus` exposes Ready, DataNotEnough,
  Playing, and
  Finished; the vendor `Reserved` value is never returned.
- A short clip below the 4096-byte threshold may stay in DataNotEnough; callers
  must send enough data or use a clip above the threshold. `write_pcm` rejects
  empty or channel-misaligned input.
- Buffer reset does not reset playback status or the sent-byte count, matching
  the vendor wrapper. A new clip uses a new `Ao`.

## Ownership and errors

`Ai` and `Ao` each have a process-wide exclusive owner (`AtomicBool` guard),
matching the OSD session pattern. Reopening while one is live returns
`AiAlreadyOpen` / `AoAlreadyOpen`; the guard is released after the fd closes on
drop. The vendor multi-user sharing of one process-wide fd is not ported because
the daemon needs one handle per device.

One shared `AudioError` covers validation, I/O, ownership, timeout, and rate
mismatch. `AacError` stays separate. After `prepare`/`set_params`, AI and AO read
`IOC_GET_FEATS`; a nonzero `actual_rate` more than 2% away from the requested
rate fails with `RateMismatch` instead of emitting grossly wrong-speed audio
(the no-resample path cannot compensate). The AK3918 ADC reports 8012 Hz for an
8000 Hz request and 47348 Hz for a 48000 Hz request, so normal clock deviation
within 2% is accepted. A zero `actual_rate` is treated as unknown and accepted.

AI start order: apply the configured source if unmuted, then `PAUSE`, `SET_PARS`,
`PREPARE`, `GET_FEATS` rate check, `PAUSE`, `RESUME` with an `int` zero (AEC/NR/AGC
bits off). AO first-write order: set source/device unless muted, then `PAUSE`,
`SET_PARS`, `PREPARE`, `GET_FEATS`; `IOC_RESUME` happens only from play-status.
Both paths always pass 16-bit format and the fixed period sizes above.

## Public API surface

- `audio::ai`: `Ai`, `AiConfig { sample_rate, channels, frame_interval_ms, source }`,
  `InputSource::{Mic, LineIn}`, `PcmFrame { data: Vec<i16>, timestamp_ms: u64 }`,
  `Ai::open/set_source/set_volume/start/stop/clear_buffer/read_frame`.
- `audio::ao`: `Ao`, `AoConfig { sample_rate, channels }`,
  `PlayStatus`, `Ao::open/set_speaker/set_volume/clear_buffer/write_pcm/notice_frame_end/play_status`.
- `audio`: shared `AudioError` and re-exports of the key AI/AO types.
- `sys::pcm` (crate-private): ABI types/constants, `PcmPort`, `DevPcm`,
  `PcmAccess`, device paths.

Defaults: `AiConfig::new` uses a 100 ms frame interval and microphone source;
AI volume range is 0..=8; AO volume range is 0..=6. Sample rate range is
8000..=64000 Hz and channels are 1..=2 for both (AAC imposes its own rate list).
AI reads require an explicit `start`; `read_frame` returns `NotRunning` otherwise.

## AAC and the `Aenc` boundary

The existing `AacEncoder` is the synchronous encoder: it already accepts
arbitrary `i16` slices, carries partial 1024-sample blocks, emits raw or 7-byte
ADTS frames, and flushes the encoder delay in `finish`. The vendor `ak_aenc`
wrapper (AI polling/capture threads, stream queue, cancellation, release) is
daemon orchestration, not a hardware primitive. Phase 5 does not add a second
`Aenc` service; the probe calls `Ai` and `AacEncoder` directly and Phase 6 wires
the same pair into the daemon push worker.

The parent plan mentions keeping a `libakaudiocodec` FFI fallback. The SDK has no
such FFI today; `audio::aac` uses vendored `vo-aacenc` only. The C daemon remains
the vendor-stream oracle and rollback. Adding an unused FFI path now would
contradict the smallest-change approach and the new path tests; low-bitrate
quality comparison remains a Phase 6 cutover gate.

## On-camera probe

`examples/audio_probe.rs` supports three modes:

```text
audio_probe capture <rate> <channels> <seconds> <output.aac>
audio_probe play <rate> <channels> <volume> <input.pcm>
audio_probe stress <rate> <channels> <cycles>
```

- `capture` opens AI, selects microphone, clears the buffer, starts capture with
  the AAC frame interval (`1024 * 1000 / rate` ms), discards the first 360 ms of
  PCM to match the vendor wrapper's startup policy, encodes live PCM with
  `AacEncoder` in ADTS mode, and flushes on finish. It writes the ADTS file and
  prints a frame/byte/encode-time summary including `startup_drop_ms=360`. A
  capture that yields no PCM after the drop is an error.
- `play` reads a raw s16le PCM file (bounded to 4 MiB), rejects empty, unaligned,
  or too-short clips that cannot reach the 4096-byte AO threshold, sends it in
  2048-byte chunks, opens AO with the given rate/channel count, enables the
  speaker, and then sets volume, clears the buffer, and enables the amplifier
  inside a closure so `set_speaker(false)` is attempted on every exit path. It
  duplicates mono through `Ao`, calls `notice_frame_end`, and polls
  `play_status` every 10 ms until Finished with a 30 s watchdog checked while
  feeding and draining. It prints expected and elapsed milliseconds. Like
  `sound_worker`, it writes ASCII `0` to
  `/sys/user-gpio/SPK_PA` (active-high shutdown) before playback and never
  restores it high; this board GPIO policy stays in the probe/daemon, not the SDK.
- `stress` repeats AI open/source/start/read/stop/drop and AO open/play a 250 ms
  tone/drain/drop several times and prints `/proc/self/fd` count and `VmRSS`
  before and after; the speaker path is turned off on every exit path, and a
  capture timeout fails the stress run instead of reporting success. The tone is
  longer than the 4096-byte threshold so the status machine can reach Finished.
- Probe errors print to stderr and exit nonzero. The probe does not touch the
  camera network or delete files; it only creates/overwrites the requested AAC
  output.

## Validation

Host validation covers the ABI constants/sizes, AI start/stop/chunking/timestamps,
source/volume/mute, AO lazy setup, mono duplication, write chunking/retries,
volume/speaker/buffer controls, and every play-status transition. Existing AAC
frame-chunking and raw/ADTS tests continue to run.

ARM validation builds `anyka-sdk` and `audio_probe`, checks `readelf -d` for the
absence of `libplat_ai`, `libplat_ao`, `libmpi_aenc`, and `libakaudiofilter`, then
on the camera with `vendor-daemon` stopped: captures 8 kHz mono, 16 kHz mono,
16 kHz stereo, and 48 kHz stereo AAC (the ADC reports 8012/47348 Hz for 8/48 kHz,
within the 2% clock tolerance),
decodes each with `ffprobe`/`ffmpeg`, plays `/mnt/anyka_hack/onvif/sounds/ok.raw`
at its 16 kHz mono format, measures status/timing, and runs the stress mode for
fd and RSS stability. `vendor-daemon` is restored and `/api/diagnostics` checked
healthy afterward. Evidence is saved under
`.superpowers/sdd/2027-01-02-anyka-sdk-audio/`.

## Deviations and deferred work

- No `libakaudiocodec` FFI fallback; the vendor daemon remains the oracle and
  rollback, and low-bitrate quality comparison is deferred to the Phase 6
  cutover gate.
- No separate `Aenc` ring/thread wrapper; `AacEncoder` already provides block
  chunking, header modes, and finish flushing. Push-worker integration is Phase 6.
- AI is pull-based with no capture thread and no automatic 360 ms startup drop;
  the API documents the vendor policy, and `audio_probe capture` discards the
  first 360 ms before encoding.
- AI/AO are single-owner per process, unlike the vendor shared handles.
- Driver-reported rates more than 2% from the request fail; normal clock
  deviation (the ADC reports 8012 Hz for 8000 Hz and 47348 Hz for 48000 Hz) is
  accepted. Filters,
  resampling, AEC/NR/AGC, ASLC/EQ, and resampler buffer paths are not ported.
- Board amplifier GPIO handling is not in the SDK; the probe mirrors the daemon
  low-only policy for hardware validation.
- Vendor debug readbacks (`IOC_GET_PARS`, `GET_SOURCES`, `GET_GAIN`) and
  `IOC_SET_SPEAKER` state tracking are omitted; only used control paths are ported.
- The implementation plan is retained until explicit permission to delete it.

## Implementation outcome

Implemented on 2027-01-02 on branch `feat/anyka-sdk-audio` (base `338797d1`).
Code commits: `64a78d82` (PCM ioctl port), `e721a757` (AI capture), `65932f86`
(AO playback), `806a7397` (probe), plus parent fixes `40fb3470`, `01acaa95`,
`94627556`, `be1dc6dd`, Claude-review fixes `1ae3d3cb`, and PR-review fixes
`17f93f1c`.

Host validation at `17f93f1c`: 262 tests pass (45 new over the 217-test
baseline), `cargo fmt --check`, clippy with `--all-targets -D warnings`, rustdoc
with `-D warnings`, and the ARM release lib/example build all pass. `readelf -d`
on `audio_probe` lists only `libgcc_s.so.1` and `libc.so.0`; no
`libplat_ai`/`libplat_ao`/`libmpi_aenc`/`libakaudiofilter` dependency exists.

Early parent-run camera smoke (192.168.2.198, `vendor-daemon` stopped; pre-review
binaries `2fb5e38f`, `094a0de6`, `d67a3058`):

- Live AAC captured and host-decoded as AAC-LC at configured rate/channels:
  8 kHz mono, 16 kHz mono, 16 kHz stereo, and 48 kHz stereo.
- Event clip `ok.raw` (16 kHz mono): expected 2043 ms, elapsed 2118 ms, status
  FINISHED.
- Stress `8000/1`: 5 and 20 cycles both ended fd 4 -> 4 and RSS 452 -> 516 KB
  (warm-up only; stable at 20 cycles).
- Hardware findings: ADC `actual_rate` is 8012 Hz for 8000 Hz and 47348 Hz for
  48000 Hz. Exact and 1% checks rejected valid hardware; the accepted guard is
  2%. Source/device routing now recovers after a partial unmute failure.
- Probe bugs found and fixed during smoke: `channels=0` bypassed alignment
  validation; the amplifier sysfs expected ASCII `0`, not a NUL byte; startup
  capture data was not discarded (now 360 ms as in the vendor wrapper).
- Camera was restored after each run; final check was top-level
  `/api/diagnostics` healthy with `degraded_services: []`.

Claude Code whole-branch review (`338797d1..be1dc6dd`) found no Critical issues
and four Important issues, all fixed in `1ae3d3cb`: the 360 ms startup policy is
documented and exercised by the probe; zero-read/zero-write guards now have
regression tests; the AO 4096-byte chunk cap is tested directly; and partial
unmute routing state is repaired and tested. Minor fixes in the same commit:
split input/output volume errors, probe seconds bound and stress speaker
teardown, corrected allocation sizing/SAFETY and test comments, added `# Errors`
docs and the `write_pcm` chunking contract. Not adopted from the review:
refactoring the existing owner guards across OSD/VI/ION and adding an
`actual_rate` accessor solely for probe output.

PR #193 reviewer fixes are in `17f93f1c`: Copilot's five inline findings and
CodeRabbit's seven inline plus two review-level findings were addressed. The
probe now rejects empty capture and clips over 4 MiB or below the 4096-byte AO
output threshold, runs playback setup inside the speaker-cleanup closure,
checks the 30 s watchdog while feeding, and fails stress on a capture timeout.
`Ai` retains partially read period bytes across read errors and invalidates the
cached route after a source ioctl so a device failure re-applies both ioctls;
`Ao::write_pcm` polls status/resumes and counts bytes after each internal
4096-byte chunk. Tests cover each new guard. All 12 inline threads have replies
and a PR-level summary covers the two review-level findings.

Final post-review camera gate (2027-01-02, code `17f93f1c`, `audio_probe`
SHA-256 `bbd3f3f4f3b2c8052e7c7d5ce060ca04fa106926131cb02b85b3c67874407b4b`,
`vendor-daemon` stopped and verified gone): live captures at 8 kHz mono, 16 kHz
mono, 16 kHz stereo, and 48 kHz stereo all decoded on the host as AAC-LC at the
configured rate/channels (`31/59/27/78` frames, all with `startup_drop_ms=360`);
`ok.raw` playback expected 2043 ms, elapsed 2119 ms, status FINISHED; 20-cycle
stress at 8000/1 held fd 4 -> 4 and RSS 452 -> 516 KB. `vendor-daemon` was
restored (PID 1030, all three sockets) and top-level `/api/diagnostics` reported
healthy with `degraded_services: []`. Evidence is under
`.superpowers/sdd/2027-01-02-anyka-sdk-audio/final2-*`.

Remaining known gaps: stereo AO playback was not exercised with a stereo clip,
audio quality was not listened to, and 64 kHz/long-duration capture was not
tested. The implementation plan is retained pending explicit permission to
delete it.
