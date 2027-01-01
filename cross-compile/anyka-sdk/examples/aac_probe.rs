// SPDX-License-Identifier: GPL-3.0-or-later
//! Encode a sine tone with the fixed-point AAC-LC encoder and write ADTS.
//!
//! Usage: aac_probe [output.aac] [sample_rate] [channels] [seconds]

use std::env;
use std::error::Error;
use std::fs::File;
use std::io::Write;
use std::time::Instant;

use anyka_sdk::audio::aac::{AacConfig, AacEncoder, AacHeaderMode};

fn main() -> Result<(), Box<dyn Error>> {
    let mut args = env::args().skip(1);
    let output_path = args.next().unwrap_or_else(|| "aac_probe.aac".to_string());
    let sample_rate = args
        .next()
        .and_then(|value| value.parse::<u32>().ok())
        .unwrap_or(8_000);
    let channels = args
        .next()
        .and_then(|value| value.parse::<u8>().ok())
        .unwrap_or(1);
    let seconds = args
        .next()
        .and_then(|value| value.parse::<usize>().ok())
        .unwrap_or(1);

    let mut config = AacConfig::new(sample_rate, channels)?;
    config.header_mode = AacHeaderMode::Adts;
    let mut encoder = AacEncoder::new(config)?;

    let frames = sample_rate as usize * seconds;
    let mut pcm = Vec::with_capacity(frames * usize::from(channels));
    for index in 0..frames {
        let phase = 2.0 * std::f32::consts::PI * 440.0 * index as f32 / sample_rate as f32;
        let sample = (phase.sin() * 0.25 * 32767.0) as i16;
        for _ in 0..channels {
            pcm.push(sample);
        }
    }

    let started = Instant::now();
    let mut encoded = encoder.push_pcm(&pcm)?;
    encoded.extend(encoder.finish()?);
    let encode_ms = started.elapsed().as_millis();
    let mut file = File::create(&output_path)?;
    let mut total = 0usize;
    for frame in &encoded {
        file.write_all(&frame.data)?;
        total += frame.data.len();
    }
    file.flush()?;
    eprintln!(
        "wrote {} AAC frames, {} bytes, {} Hz, {} channel(s) to {output_path} (encoded in {encode_ms} ms)",
        encoded.len(),
        total,
        sample_rate,
        channels
    );
    Ok(())
}
