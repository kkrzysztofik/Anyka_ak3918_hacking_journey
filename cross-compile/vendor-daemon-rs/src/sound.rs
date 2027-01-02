//! Event-sound playback for `CMD_AUDIO_PLAY` (Phase 6b Task 10).
//!
//! Ported from the C daemon's `sound.c`/`sound_worker.c`: the wire parser,
//! the SD-card path confinement, and the one-clip-at-a-time playback worker
//! over the SDK's [`Ao`] output. Only one clip may play at a time; the busy
//! guard is an `AtomicBool` claimed by the handler before the worker spawns
//! and cleared last by the worker on every exit path.
//!
//! Hardware policy: the speaker is enabled before the first frame and
//! disabled on every exit after the device opened; the amplifier shutdown
//! pin (`SPK_PA`, active high) is driven low exactly once per play and
//! never restored, matching the measured board behaviour. A play that
//! cannot enable the amplifier aborts instead of pumping PCM into a silent
//! output stage.

#[cfg(test)]
mod tests;

use std::fs::File;
use std::io::{Read, Write};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use anyka_sdk::audio::{Ao, AoConfig, PlayStatus};

/// Longest clip path accepted on the wire, NUL included (C `SOUND_PATH_MAX`).
pub const SOUND_PATH_MAX: usize = 256;
/// The SD-card payload tree playback paths must live under
/// (C `SOUND_PATH_PREFIX`).
pub const SOUND_PATH_PREFIX: &str = "/mnt/anyka_hack/";
/// The DAC volume maximum; the SDK range is `0..=6` and 0 is mute
/// (C `SOUND_VOLUME_MAX`).
pub const SOUND_VOLUME_MAX: i32 = 6;

/// Read chunk size (C `SOUND_CHUNK_BYTES`).
const PLAY_CHUNK_BYTES: usize = 2048;
/// A wedged play must not hold the DAC forever: clips are chimes, anything
/// past this is a fault (C `SOUND_MAX_MS`).
const PLAY_WATCHDOG: Duration = Duration::from_secs(30);
/// Sleep between drain polls (C's 10 ms `nanosleep`).
const DRAIN_POLL: Duration = Duration::from_millis(10);
/// The amplifier shutdown pin. It is ACTIVE HIGH — the name reads like an
/// enable, but measured on the board `1` shuts the amplifier off and `0`
/// enables it. The pin is low at boot and the SDK never touches it, so the
/// worker only ever drives it low and never restores it.
const SPK_PA_PATH: &str = "/sys/user-gpio/SPK_PA";

/// One parsed `CMD_AUDIO_PLAY` request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SoundRequest {
    /// Clip sample rate in Hz.
    pub sample_rate: u32,
    /// Channel count as sent on the wire; playback forces mono because the
    /// shipped clips are mono s16le and the SDK duplicates each sample.
    pub channel_num: u32,
    /// DAC volume, already clamped to `0..=SOUND_VOLUME_MAX`.
    pub volume: i32,
    /// Validated absolute clip path under [`SOUND_PATH_PREFIX`].
    pub path: PathBuf,
}

/// Why a `CMD_AUDIO_PLAY` payload or clip was rejected.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SoundError {
    /// The payload is shorter than the 16-byte header.
    #[error("payload shorter than the sound header")]
    TooShort,
    /// The wire sample rate is zero.
    #[error("sample rate is zero")]
    ZeroRate,
    /// The declared path length is zero, above [`SOUND_PATH_MAX`], or runs
    /// past the end of the request.
    #[error("path length {0} is outside 1..={SOUND_PATH_MAX} or the request")]
    BadPathLen(u32),
    /// The sender must NUL-terminate the path; the daemon never synthesises
    /// a terminator.
    #[error("path is not NUL-terminated")]
    MissingNul,
    /// The path is not absolute.
    #[error("clip path is not absolute")]
    RelativePath,
    /// The path contains a `/..` component and escapes the payload tree.
    #[error("clip path escapes the payload tree")]
    PathEscape,
    /// The path is outside [`SOUND_PATH_PREFIX`].
    #[error("clip path is outside {SOUND_PATH_PREFIX}")]
    OutsidePayloadTree,
    /// The clip is not a regular file.
    #[error("clip is not a regular file")]
    NotRegularFile,
    /// An audio device or amplifier failure while playing a clip. The SDK
    /// error travels as text: `AudioError` does not support equality
    /// comparison, which this enum derives for the parser tests.
    #[error("audio playback failure: {0}")]
    Audio(String),
    /// A file or device I/O failure.
    #[error("sound I/O failure: {0}")]
    Io(String),
}

impl From<std::io::Error> for SoundError {
    fn from(err: std::io::Error) -> Self {
        SoundError::Io(err.to_string())
    }
}

/// Parse and validate a `CMD_AUDIO_PLAY` payload.
///
/// Wire layout: `[u32 rate][u32 channels][u32 volume][u32 path_len][path`,
/// `path_len bytes, last one NUL]`. The validation order matches the C
/// parser: header length, rate, volume clamp, path length and NUL, then the
/// path confinement rules. An embedded NUL truncates the path exactly like
/// the C `strlen`/`strstr` views do.
///
/// # Errors
///
/// Returns a [`SoundError`] describing the first rule the payload violates.
pub fn parse_play_req(payload: &[u8]) -> Result<SoundRequest, SoundError> {
    if payload.len() < 16 {
        return Err(SoundError::TooShort);
    }
    let sample_rate = u32::from_le_bytes([payload[0], payload[1], payload[2], payload[3]]);
    if sample_rate == 0 {
        return Err(SoundError::ZeroRate);
    }
    let channel_num = u32::from_le_bytes([payload[4], payload[5], payload[6], payload[7]]);
    // C casts the wire u32 to int, so 0xFFFF_FFFF reads as -1 and clamps to
    // 0; the `as`-style i32 reinterpretation reproduces that bit pattern.
    let volume_raw = i32::from_le_bytes([payload[8], payload[9], payload[10], payload[11]]);
    let volume = volume_raw.clamp(0, SOUND_VOLUME_MAX);
    let path_len = u32::from_le_bytes([payload[12], payload[13], payload[14], payload[15]]);
    // Reject a length that overruns the request or the path field before any
    // copy, so a lying path_len can never overread. path_len <= 256 makes
    // `16 + path_len` overflow-free.
    if path_len == 0 || path_len > SOUND_PATH_MAX as u32 || 16 + path_len as usize > payload.len() {
        return Err(SoundError::BadPathLen(path_len));
    }
    let region = &payload[16..16 + path_len as usize];
    // The sender must NUL-terminate; we never synthesise one. path_len >= 1
    // was proven above, but the comparison stays total regardless.
    if region.last() != Some(&0) {
        return Err(SoundError::MissingNul);
    }
    // C validates the NUL-terminated copy: an embedded NUL truncates the
    // path rather than failing the request.
    let end = region
        .iter()
        .position(|&byte| byte == 0)
        .unwrap_or(region.len());
    let path = validate_path_bytes(&region[..end])?;
    Ok(SoundRequest {
        sample_rate,
        channel_num,
        volume,
        path,
    })
}

/// Confine a NUL-free path-byte slice to the SD-card payload tree.
///
/// The rule order matches C: absolute, no `/../` component, no trailing
/// `/..`, then the [`SOUND_PATH_PREFIX`] prefix.
///
/// # Errors
///
/// Returns [`SoundError::RelativePath`], [`SoundError::PathEscape`], or
/// [`SoundError::OutsidePayloadTree`] for the first rule violated.
pub fn validate_path_bytes(bytes: &[u8]) -> Result<PathBuf, SoundError> {
    if bytes.first() != Some(&b'/') {
        return Err(SoundError::RelativePath);
    }
    if bytes.windows(4).any(|window| window == b"/../") {
        return Err(SoundError::PathEscape);
    }
    if bytes.len() >= 3 && bytes[bytes.len() - 3..] == *b"/.." {
        return Err(SoundError::PathEscape);
    }
    if !bytes.starts_with(SOUND_PATH_PREFIX.as_bytes()) {
        return Err(SoundError::OutsidePayloadTree);
    }
    // The path came from the wire, so build it from raw bytes: a String
    // round-trip would reject non-UTF-8 names the C daemon accepts.
    Ok(PathBuf::from(std::ffi::OsStr::from_bytes(bytes)))
}

/// Whether `path` exists and is a regular file (C's `stat` + `S_ISREG`).
pub fn check_clip(path: &Path) -> bool {
    path.metadata().is_ok_and(|metadata| metadata.is_file())
}

/// Convert little-endian s16le bytes into samples, dropping a trailing odd
/// byte that has no whole sample (C's `len / 2` pair count).
pub fn le_pairs_to_i16(bytes: &[u8]) -> Vec<i16> {
    bytes
        .chunks_exact(2)
        .map(|pair| i16::from_le_bytes([pair[0], pair[1]]))
        .collect()
}

/// Clears the one-clip busy flag when playback returns or unwinds.
struct BusyGuard<'a>(&'a AtomicBool);

impl Drop for BusyGuard<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

/// Drive one clip to completion on the worker thread, then clear `busy`.
///
/// The guard clears the busy flag LAST on every normal exit or unwind, after
/// the DAC and the amplifier pin are left in their final state (C's `done:`
/// label).
pub fn run_playback(request: &SoundRequest, busy: &AtomicBool) {
    let _busy = BusyGuard(busy);
    let start = Instant::now();
    // Re-stat: the handler's check is an early gate; the file may have
    // changed in between, and C's worker re-stats too.
    if !check_clip(&request.path) {
        crate::logging::init().warn(&format!(
            "sound: refusing non-regular path: {}",
            request.path.display()
        ));
        return;
    }
    if let Err(err) = play_clip(request, start) {
        crate::logging::init().warn(&format!(
            "sound: playback failed: {err} path={}",
            request.path.display()
        ));
    }
}

/// Open the device and clip, play, and leave the speaker disabled on every
/// exit after the device opened (C's every-exit rule).
fn play_clip(request: &SoundRequest, start: Instant) -> Result<(), SoundError> {
    let mut file = File::open(&request.path)?;
    // The wire clips are mono s16le; the SDK duplicates each mono sample
    // into L/R, so the device always opens with one channel.
    let mut ao = Ao::open(AoConfig::new(request.sample_rate, 1))
        .map_err(|err| SoundError::Audio(err.to_string()))?;
    let outcome = play_inner(&mut ao, &mut file, request, start);
    // C disables the speaker on every exit after ak_ao_open, including the
    // watchdog and send-failure paths.
    if let Err(err) = ao.set_speaker(false) {
        crate::logging::init().warn(&format!("sound: speaker disable failed: {err}"));
    }
    let sent = outcome?;
    crate::logging::init().info(&format!(
        "event=sound_played path={} bytes={sent} volume={}",
        request.path.display(),
        request.volume
    ));
    Ok(())
}

/// The setup-then-pump-then-drain body, after the device and clip are open.
///
/// Returns the number of DA-side stereo bytes handed to the driver, or the
/// setup/amplifier failure that aborted before any PCM was sent. Read and
/// write failures inside the pump end the clip but still run the frame-end
/// notice and the drain, exactly like C.
fn play_inner(
    ao: &mut Ao,
    file: &mut File,
    request: &SoundRequest,
    start: Instant,
) -> Result<u64, SoundError> {
    // Vendor-demo order: speaker, volume, buffer clear — all mandatory
    // before the first frame. Unlike C (which ignores these calls), the SDK
    // surfaces their failures and a misconfigured device must not play.
    if let Err(err) = ao.set_speaker(true) {
        return Err(SoundError::Audio(err.to_string()));
    }
    // The parse already clamped to 0..=6, so the cast is in range.
    if let Err(err) = ao.set_volume(request.volume.clamp(0, SOUND_VOLUME_MAX) as u8) {
        return Err(SoundError::Audio(err.to_string()));
    }
    if let Err(err) = ao.clear_buffer() {
        return Err(SoundError::Audio(err.to_string()));
    }
    // Abort rather than pump PCM into a silent output stage: every layer
    // above the amplifier would still report success.
    enable_amplifier()?;
    let sent = pump_clip(ao, file, start);
    // One frame-end notice for the whole clip, not per chunk (C).
    if let Err(err) = ao.notice_frame_end() {
        crate::logging::init().warn(&format!("sound: frame-end notice failed: {err}"));
    }
    drain_clip(ao, sent, start);
    Ok(sent)
}

/// Drive the amplifier shutdown pin low (enable) with exactly one write.
///
/// The open is write-only WITHOUT create: a sysfs attribute wants a single
/// `write()` of the value, and stdio's implied `O_CREAT` would let a later
/// edit split the value across two syscalls the kernel parses independently.
fn enable_amplifier() -> Result<(), SoundError> {
    let mut pin = std::fs::OpenOptions::new().write(true).open(SPK_PA_PATH)?;
    pin.write_all(b"0")?;
    Ok(())
}

/// Send the clip in chunks until EOF, a send failure, or the watchdog.
///
/// Returns DA-side stereo bytes (each mono sample becomes four). A trailing
/// odd byte is dropped; a failed send ends the pump but the caller still
/// runs the frame-end notice and drain, like C.
fn pump_clip(ao: &mut Ao, file: &mut File, start: Instant) -> u64 {
    let mut chunk = [0u8; PLAY_CHUNK_BYTES];
    let mut sent: u64 = 0;
    loop {
        // C checks the watchdog before every chunk, including the first.
        if start.elapsed() > PLAY_WATCHDOG {
            crate::logging::init().warn("sound: watchdog: aborting pump");
            break;
        }
        let count = match file.read(&mut chunk) {
            Ok(0) => break,
            Ok(count) => count,
            Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(err) => {
                crate::logging::init().warn(&format!("sound: clip read failed: {err}"));
                break;
            }
        };
        let pcm = le_pairs_to_i16(&chunk[..count]);
        if let Err(err) = ao.write_pcm(&pcm) {
            crate::logging::init().warn(&format!("sound: write failed: {err} sent={sent}"));
            break;
        }
        // DA-side stereo bytes: one mono sample becomes an L/R pair (4).
        sent += pcm.len() as u64 * 4;
    }
    sent
}

/// Wait for the DA to play what was queued, with the watchdog.
///
/// Only queued clips drain: with `sent == 0` the handle sits in
/// `DataNotEnough` forever and the loop would hold the DAC for the full
/// watchdog (C's guard, which the vendor demo lacks).
fn drain_clip(ao: &mut Ao, sent: u64, start: Instant) {
    if sent == 0 {
        return;
    }
    loop {
        if start.elapsed() > PLAY_WATCHDOG {
            crate::logging::init().warn("sound: watchdog: drain timed out");
            return;
        }
        match ao.play_status() {
            Ok(PlayStatus::Finished) => return,
            Ok(_) => {}
            Err(err) => {
                crate::logging::init().warn(&format!("sound: play status failed: {err}"));
                return;
            }
        }
        thread::sleep(DRAIN_POLL);
    }
}
