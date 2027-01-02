// SPDX-License-Identifier: GPL-3.0-or-later
//! On-camera audio probe: live AAC capture, one PCM clip playback, and a
//! repeated capture/playback stress loop for fd and RSS checks.
//!
//! Usage:
//!   audio_probe capture <rate> <channels> <seconds> <output.aac>
//!   audio_probe play <rate> <channels> <volume> <input.pcm>
//!   audio_probe stress <rate> <channels> <cycles>

use std::env;
use std::error::Error;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::PathBuf;
use std::str::FromStr;
use std::thread;
use std::time::{Duration, Instant};

use anyka_sdk::audio::aac::{AacConfig, AacEncoder, AacHeaderMode};
use anyka_sdk::audio::{Ai, AiConfig, Ao, AoConfig, AudioError, InputSource, PlayStatus};

const USAGE: &str = concat!(
    "usage:\n",
    "  audio_probe capture <rate> <channels> <seconds> <output.aac>\n",
    "  audio_probe play <rate> <channels> <volume> <input.pcm>\n",
    "  audio_probe stress <rate> <channels> <cycles>",
);
const SPK_PA_PATH: &str = "/sys/user-gpio/SPK_PA";
/// One converted chunk never exceeds this many bytes on the wire.
const PLAY_CHUNK_BYTES: usize = 2048;
/// The vendor AI wrapper discards the first 360 ms of each capture session.
const CAPTURE_DROP_MS: u64 = 360;
/// Keep the probe's clip allocation well inside the 24 MB target budget.
const MAX_CLIP_BYTES: u64 = 4 * 1024 * 1024;
/// AO needs at least its 4096-byte driver threshold before it can finish.
const MIN_OUTPUT_BYTES: usize = 4096;
const STRESS_TONE_MS: u64 = 250;
const STRESS_TONE_HZ: f64 = 440.0;
const PLAY_WATCHDOG: Duration = Duration::from_secs(30);

fn main() -> Result<(), Box<dyn Error>> {
    let mut args = env::args().skip(1);
    let Some(command) = args.next() else {
        return Err(invalid_input("missing command").into());
    };
    let rest: Vec<String> = args.collect();
    match command.as_str() {
        "capture" => capture(rest),
        "play" => play(rest),
        "stress" => stress(rest),
        other => Err(invalid_input(format!("unknown command {other}")).into()),
    }
}

fn invalid_input(message: impl Into<String>) -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidInput,
        format!("{}\n{USAGE}", message.into()),
    )
}

fn parse_arg<T>(value: &str, what: &str) -> Result<T, Box<dyn Error>>
where
    T: FromStr,
    T::Err: std::fmt::Display,
{
    value
        .parse::<T>()
        .map_err(|_| invalid_input(format!("{what} must be a number, got {value}")).into())
}

fn timed_out(message: &'static str) -> Box<dyn Error> {
    Box::new(io::Error::new(io::ErrorKind::TimedOut, message))
}

/// Enable the speaker amplifier. The board amp is active-low only; writing
/// `1` is never done.
fn enable_amplifier() -> Result<(), Box<dyn Error>> {
    let mut spk = OpenOptions::new().write(true).open(SPK_PA_PATH)?;
    spk.write_all(b"0")?;
    Ok(())
}

fn capture(args: Vec<String>) -> Result<(), Box<dyn Error>> {
    if args.len() != 4 {
        return Err(invalid_input("capture needs rate channels seconds output").into());
    }
    let rate: u32 = parse_arg(&args[0], "rate")?;
    let channels: u8 = parse_arg(&args[1], "channels")?;
    let seconds: u64 = parse_arg(&args[2], "seconds")?;
    let output = PathBuf::from(&args[3]);
    if !(1..=3600).contains(&seconds) {
        return Err(invalid_input("seconds must be 1..=3600").into());
    }

    let mut aac_config = AacConfig::new(rate, channels)?;
    aac_config.header_mode = AacHeaderMode::Adts;
    let mut encoder = AacEncoder::new(aac_config)?;
    let frame_interval_ms = u16::try_from(1024_u64 * 1000 / u64::from(rate)).map_err(|_| {
        invalid_input(format!(
            "rate {rate} leaves no room for a 1024-sample frame"
        ))
    })?;
    let mut ai_config = AiConfig::new(rate, channels);
    ai_config.frame_interval_ms = frame_interval_ms;

    let mut ai = Ai::open(ai_config)?;
    ai.set_source(InputSource::Mic)?;
    ai.clear_buffer()?;
    ai.start()?;

    let mut out_file = File::create(&output)?;
    let deadline = Instant::now() + Duration::from_secs(seconds);
    let mut frames = 0_u64;
    let mut bytes = 0_u64;
    let mut pcm_samples = 0_u64;
    let mut encode_ms = 0_u128;
    let channels_usize = usize::from(channels);
    let mut drop_frames = (u64::from(rate) * CAPTURE_DROP_MS / 1000) as usize;
    loop {
        if Instant::now() >= deadline {
            break;
        }
        match ai.read_frame(Some(Duration::from_millis(200))) {
            Ok(frame) => {
                let frame_frames = frame.data.len() / channels_usize;
                let skip_samples = if drop_frames >= frame_frames {
                    drop_frames -= frame_frames;
                    frame.data.len()
                } else {
                    let skip = drop_frames * channels_usize;
                    drop_frames = 0;
                    skip
                };
                if skip_samples == frame.data.len() {
                    continue;
                }
                let pcm = &frame.data[skip_samples..];
                pcm_samples += pcm.len() as u64;
                let started = Instant::now();
                let packets = encoder.push_pcm(pcm)?;
                encode_ms += started.elapsed().as_millis();
                for packet in packets {
                    out_file.write_all(&packet.data)?;
                    frames += 1;
                    bytes += packet.data.len() as u64;
                }
            }
            Err(AudioError::Timeout) => continue,
            Err(error) => return Err(error.into()),
        }
    }
    ai.stop()?;
    if pcm_samples == 0 {
        return Err(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            "capture produced no PCM after startup discard",
        )
        .into());
    }
    let started = Instant::now();
    let tail = encoder.finish()?;
    encode_ms += started.elapsed().as_millis();
    for packet in tail {
        out_file.write_all(&packet.data)?;
        frames += 1;
        bytes += packet.data.len() as u64;
    }
    out_file.flush()?;
    println!(
        "capture: rate={rate} channels={channels} frames={frames} bytes={bytes} pcm_samples={pcm_samples} startup_drop_ms={CAPTURE_DROP_MS} encode_ms={encode_ms} path={}",
        output.display(),
    );
    Ok(())
}

fn play(args: Vec<String>) -> Result<(), Box<dyn Error>> {
    if args.len() != 4 {
        return Err(invalid_input("play needs rate channels volume input").into());
    }
    let rate: u32 = parse_arg(&args[0], "rate")?;
    let channels: u8 = parse_arg(&args[1], "channels")?;
    let volume: u8 = parse_arg(&args[2], "volume")?;
    let input = PathBuf::from(&args[3]);
    if !(1..=2).contains(&channels) {
        return Err(invalid_input("channels must be 1 or 2").into());
    }

    let handle = File::open(&input)?;
    let declared = handle.metadata()?.len();
    let mut data = Vec::with_capacity(declared.min(MAX_CLIP_BYTES) as usize);
    let mut limited = handle.take(MAX_CLIP_BYTES + 1);
    limited.read_to_end(&mut data)?;
    if data.len() as u64 > MAX_CLIP_BYTES {
        return Err(invalid_input(format!("input clip exceeds {MAX_CLIP_BYTES} bytes")).into());
    }
    let channels_usize = usize::from(channels);
    if data.is_empty()
        || !data.len().is_multiple_of(2)
        || !data.len().is_multiple_of(2 * channels_usize)
    {
        return Err(invalid_input(
            "input must be non-empty with a byte length divisible by 2 * channels",
        )
        .into());
    }
    let bytes_out = data.len() / channels_usize * 2;
    if bytes_out < MIN_OUTPUT_BYTES {
        return Err(invalid_input("input must produce at least 4096 stereo output bytes").into());
    }

    let mut ao = Ao::open(AoConfig::new(rate, channels))?;
    ao.set_speaker(true)?;
    let play_start = Instant::now();
    let outcome = (|| -> Result<(), Box<dyn Error>> {
        ao.set_volume(volume)?;
        ao.clear_buffer()?;
        enable_amplifier()?;
        for chunk in data.chunks(PLAY_CHUNK_BYTES) {
            if play_start.elapsed() >= PLAY_WATCHDOG {
                return Err(timed_out("playback did not finish within 30 s"));
            }
            let samples: Vec<i16> = chunk
                .chunks_exact(2)
                .map(|pair| i16::from_le_bytes([pair[0], pair[1]]))
                .collect();
            ao.write_pcm(&samples)?;
        }
        ao.notice_frame_end()?;
        loop {
            if play_start.elapsed() >= PLAY_WATCHDOG {
                return Err(timed_out("playback did not finish within 30 s"));
            }
            if ao.play_status()? == PlayStatus::Finished {
                break;
            }
            thread::sleep(Duration::from_millis(10));
        }
        Ok(())
    })();
    // Best effort: turn the speaker path off; the board amplifier stays
    // enabled (low) by design and is never restored high.
    let _ = ao.set_speaker(false);
    outcome?;

    let elapsed_ms = play_start.elapsed().as_millis();
    let sample_frames = data.len() / (2 * channels_usize);
    let expected_ms = sample_frames as u128 * 1000 / u128::from(rate);
    println!(
        "play: rate={rate} channels={channels} expected_ms={expected_ms} elapsed_ms={elapsed_ms} status=FINISHED bytes_out={bytes_out} path={}",
        input.display(),
    );
    Ok(())
}

fn stress(args: Vec<String>) -> Result<(), Box<dyn Error>> {
    if args.len() != 3 {
        return Err(invalid_input("stress needs rate channels cycles").into());
    }
    let rate: u32 = parse_arg(&args[0], "rate")?;
    let channels: u8 = parse_arg(&args[1], "channels")?;
    let cycles: u32 = parse_arg(&args[2], "cycles")?;
    if cycles == 0 {
        return Err(invalid_input("cycles must be at least 1").into());
    }

    let fd_before = fd_count()?;
    let rss_before_kb = vm_rss_kb()?;
    enable_amplifier()?;
    for _ in 0..cycles {
        let mut ai_config = AiConfig::new(rate, channels);
        ai_config.frame_interval_ms = 100;
        let mut ai = Ai::open(ai_config)?;
        ai.set_source(InputSource::Mic)?;
        ai.clear_buffer()?;
        ai.start()?;
        match ai.read_frame(Some(Duration::from_secs(1))) {
            Ok(_) => {}
            Err(AudioError::Timeout) => {
                return Err(timed_out("stress capture produced no frame within 1 s"));
            }
            Err(error) => return Err(error.into()),
        }
        ai.stop()?;
        drop(ai);

        let mut ao = Ao::open(AoConfig::new(rate, channels))?;
        ao.set_speaker(true)?;
        let outcome = (|| -> Result<(), Box<dyn Error>> {
            ao.set_volume(1)?;
            ao.clear_buffer()?;
            let tone_frames = usize::try_from(u64::from(rate) * STRESS_TONE_MS / 1000)?;
            let chunk_samples = if channels == 1 { 1024 } else { 2048 };
            let mut sent = 0_usize;
            while sent < tone_frames {
                let end = (sent + chunk_samples).min(tone_frames);
                let mut chunk = Vec::with_capacity((end - sent) * usize::from(channels));
                for frame in sent..end {
                    let sample = tone_sample(frame, rate);
                    for _ in 0..usize::from(channels) {
                        chunk.push(sample);
                    }
                }
                ao.write_pcm(&chunk)?;
                sent = end;
            }
            ao.notice_frame_end()?;
            let cycle_start = Instant::now();
            loop {
                if cycle_start.elapsed() >= PLAY_WATCHDOG {
                    return Err(timed_out("stress playback did not finish within 30 s"));
                }
                if ao.play_status()? == PlayStatus::Finished {
                    break;
                }
                thread::sleep(Duration::from_millis(10));
            }
            Ok(())
        })();
        let _ = ao.set_speaker(false);
        outcome?;
        drop(ao);
    }

    let fd_after = fd_count()?;
    let rss_after_kb = vm_rss_kb()?;
    println!(
        "stress: done cycles={cycles} fd_before={fd_before} fd_after={fd_after} rss_before_kb={rss_before_kb} rss_after_kb={rss_after_kb}",
    );
    Ok(())
}

fn tone_sample(frame: usize, rate: u32) -> i16 {
    let phase = 2.0 * std::f64::consts::PI * STRESS_TONE_HZ * frame as f64 / rate as f64;
    let amplitude = f64::from(i16::MAX) / 2.0;
    (phase.sin() * amplitude).trunc() as i16
}

fn fd_count() -> Result<u64, Box<dyn Error>> {
    Ok(fs::read_dir("/proc/self/fd")?.count() as u64)
}

fn vm_rss_kb() -> Result<u64, Box<dyn Error>> {
    let status = fs::read_to_string("/proc/self/status")?;
    for line in status.lines() {
        if let Some(rest) = line.strip_prefix("VmRSS:") {
            let kb = rest.trim().trim_end_matches(" kB").trim();
            return Ok(kb.parse()?);
        }
    }
    Err(io::Error::new(
        io::ErrorKind::NotFound,
        "VmRSS missing from /proc/self/status",
    )
    .into())
}
