// SPDX-License-Identifier: GPL-3.0-or-later
//! Encode synthetic YUV420 through the Hantro 8290 and write Annex B.
//!
//! Usage: venc_probe [output.h264] [frames]

use std::env;
use std::error::Error;
use std::fs::File;
use std::io::Write;
use std::time::{Duration, Instant};

use anyka_sdk::h264::job::EncoderConfig;
use anyka_sdk::h264::rc::RcConfig;
use anyka_sdk::sys::ion::IonPool;
use anyka_sdk::venc::hantro::{HantroDevice, HantroSession};

fn main() -> Result<(), Box<dyn Error>> {
    let mut args = env::args().skip(1);
    let output_path = args.next().unwrap_or_else(|| "venc_probe.h264".to_string());
    let frames = args
        .next()
        .and_then(|value| value.parse::<u32>().ok())
        .unwrap_or(10);

    let video = EncoderConfig::default();
    let rc = RcConfig {
        width: video.width,
        height: video.height,
        bitrate: 2_000_000,
        fps_num: 25,
        fps_den: 1,
        gop_len: 50,
        frame_rc: true,
        cbr: true,
        ..RcConfig::default()
    };

    let pool = IonPool::new()?;
    let mut device = HantroDevice::open()?;
    let mut session = HantroSession::new(video, rc, &pool)?;

    let width = video.width as usize;
    let height = video.height as usize;
    let luma = width * height;
    let chroma = luma / 4;
    let input_size = luma + 2 * chroma;
    let output_size = ((luma / 2).max(128 * 1024) + 7) & !7;
    let mut input = pool.alloc(input_size)?;
    let mut output = pool.alloc(output_size)?;
    let mut file = File::create(&output_path)?;

    let mut total = 0usize;
    for frame in 0..frames {
        {
            let bytes = input.bytes_mut();
            for (index, pixel) in bytes[..luma].iter_mut().enumerate() {
                let x = (index % width) as u32;
                let y = (index / width) as u32;
                *pixel = ((x / 2 + y / 2 + frame * 5) & 0xff) as u8;
            }
            bytes[luma..].fill(128);
        }
        let started = Instant::now();
        let done = device.encode(
            &mut session,
            &input,
            &mut output,
            Duration::from_millis(500),
        )?;
        let elapsed = started.elapsed();
        file.write_all(&output.bytes()[..done.bytes])?;
        total += done.bytes;
        eprintln!(
            "frame {frame}: {} bytes, intra={}, {} us",
            done.bytes,
            done.intra,
            elapsed.as_micros()
        );
    }
    file.flush()?;
    eprintln!("wrote {total} bytes to {output_path}");
    Ok(())
}
