// SPDX-License-Identifier: GPL-3.0-or-later
//! Capture real sensor frames through the Rust VI/ISP path.
//!
//! Usage: vi_probe [config_path] [frames] [cycles] [restarts] [hold_checks]

use std::env;
use std::error::Error;
use std::fmt;
use std::path::Path;
use std::time::Duration;

use anyka_sdk::isp::SensorCfg;
use anyka_sdk::sys::ion::IonPool;
use anyka_sdk::vi::{ChannelAttr, Rect, Resolution, Vi, ViError, ViFrame};

#[derive(Debug)]
struct ProbeError(String);

impl fmt::Display for ProbeError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl Error for ProbeError {}

fn fail<T>(message: impl Into<String>) -> Result<T, Box<dyn Error>> {
    Err(Box::new(ProbeError(message.into())))
}

fn channel_len(width: u32, height: u32) -> u64 {
    u64::from(width) * u64::from(height) * 3 / 2
}

fn fnv1a64(bytes: &[u8]) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    for &byte in bytes {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

fn min_max(bytes: &[u8]) -> Option<(u8, u8)> {
    let mut iter = bytes.iter();
    let first = *iter.next()?;
    let mut min = first;
    let mut max = first;
    for &byte in iter {
        if byte < min {
            min = byte;
        }
        if byte > max {
            max = byte;
        }
    }
    Some((min, max))
}

fn verify_frame(
    frame: &ViFrame,
    label: &str,
    expected_main: u64,
    expected_sub: u64,
    previous: &mut Option<(u64, u64, u64, u64)>,
) -> Result<(), Box<dyn Error>> {
    if frame.main_len() as u64 != expected_main {
        return fail(format!(
            "{label}: main len {} != {expected_main}",
            frame.main_len()
        ));
    }
    if frame.sub_len() as u64 != expected_sub {
        return fail(format!(
            "{label}: sub len {} != {expected_sub}",
            frame.sub_len()
        ));
    }
    let main = frame.main();
    let Some((min, max)) = min_max(main) else {
        return fail(format!("{label}: empty main frame"));
    };
    if min == max {
        return fail(format!("{label}: uniform main frame (all bytes {min})"));
    }
    let hash = fnv1a64(main);
    let sub_bytes = frame.sub();
    let Some((sub_min, sub_max)) = min_max(sub_bytes) else {
        return fail(format!("{label}: empty sub frame"));
    };
    if sub_min == sub_max {
        return fail(format!("{label}: uniform sub frame (all bytes {sub_min})"));
    }
    let sub_hash = fnv1a64(sub_bytes);
    if let Some((previous_seq, previous_ts, previous_hash, previous_sub_hash)) = *previous {
        if hash == previous_hash {
            return fail(format!("{label}: stale main frame (hash 0x{hash:016x})"));
        }
        if sub_hash == previous_sub_hash {
            return fail(format!("{label}: stale sub frame (hash 0x{sub_hash:016x})"));
        }
        if frame.seq() <= previous_seq {
            return fail(format!(
                "{label}: sequence did not increase ({} <= {previous_seq})",
                frame.seq()
            ));
        }
        if frame.timestamp_ms() <= previous_ts {
            return fail(format!(
                "{label}: timestamp did not increase ({} <= {previous_ts})",
                frame.timestamp_ms()
            ));
        }
    }
    println!(
        "{label}: seq={} ts_ms={} main_len={} sub_len={} main_hash=0x{hash:016x} main_min={min} main_max={max} sub_hash=0x{sub_hash:016x} sub_min={sub_min} sub_max={sub_max}",
        frame.seq(),
        frame.timestamp_ms(),
        frame.main_len(),
        frame.sub_len()
    );
    *previous = Some((frame.seq(), frame.timestamp_ms(), hash, sub_hash));
    Ok(())
}
fn main() -> Result<(), Box<dyn Error>> {
    let mut args = env::args().skip(1);
    let config_path = args.next().unwrap_or_else(|| "/data/sensor".to_string());
    let frames = match args.next() {
        Some(value) => value.parse::<u32>()?,
        None => 10,
    };
    let cycles = match args.next() {
        Some(value) => value.parse::<u32>()?,
        None => 1,
    };
    let restarts = match args.next() {
        Some(value) => value.parse::<u32>()?,
        None => 0,
    };
    let hold_checks = match args.next() {
        Some(value) => value.parse::<u32>()?,
        None => 0,
    };
    if frames == 0 || cycles == 0 {
        return fail("frames and cycles must be greater than zero");
    }

    let cfg = SensorCfg::load(Path::new(&config_path))?;
    println!(
        "config: {} (sensor 0x{:04x}, style {})",
        cfg.source().display(),
        cfg.sensor_id(),
        cfg.style_id()
    );
    let pool = IonPool::new()?;
    for cycle in 0..cycles {
        let mut vi = Vi::open(&cfg, pool.clone())?;
        for diagnostic in vi.isp_diagnostics() {
            println!(
                "cycle {cycle}: isp diagnostic module={} command=0x{:08x} errno={}",
                diagnostic.module_id, diagnostic.command, diagnostic.errno
            );
        }
        let sensor = vi.sensor_resolution()?;
        println!("cycle {cycle}: sensor {}x{}", sensor.width, sensor.height);
        let sub = Resolution {
            width: 640,
            height: 360,
        };
        let expected_main = channel_len(sensor.width, sensor.height);
        let expected_sub = channel_len(sub.width, sub.height);
        vi.set_channel_attr(ChannelAttr {
            crop: Rect {
                left: 0,
                top: 0,
                width: sensor.width,
                height: sensor.height,
            },
            main: sensor,
            sub,
        })?;
        vi.capture_on()?;

        let mut previous: Option<(u64, u64, u64, u64)> = None;
        for frame_index in 0..frames {
            let frame = vi.get_frame(Duration::from_secs(2))?;
            if frame_index == 0 && frame.seq() < 4 {
                return fail(format!(
                    "cycle {cycle}: first usable sequence {} < 4 (startup drops)",
                    frame.seq()
                ));
            }
            verify_frame(
                &frame,
                &format!("cycle {cycle}"),
                expected_main,
                expected_sub,
                &mut previous,
            )?;
        }
        for hold in 0..hold_checks {
            let mut held = Vec::with_capacity(4);
            for acquire in 0..4 {
                match vi.get_frame(Duration::from_secs(2)) {
                    Ok(frame) => held.push(frame),
                    Err(ViError::Timeout(_)) => {
                        println!(
                            "cycle {cycle}: lease-saturation {hold}: driver stalled after {} held frame(s)",
                            held.len()
                        );
                        break;
                    }
                    Err(error) => {
                        return fail(format!(
                            "cycle {cycle}: lease-saturation {hold} acquire {acquire} failed: {error}"
                        ));
                    }
                }
            }
            if held.is_empty() {
                return fail(format!(
                    "cycle {cycle}: lease-saturation {hold} could not acquire any frame"
                ));
            }
            if held.len() == 4 {
                match vi.get_frame(Duration::from_millis(50)) {
                    Err(ViError::Timeout(_)) => {}
                    Err(other) => {
                        return fail(format!(
                            "cycle {cycle}: get_frame with all slots leased failed: {other:?}"
                        ));
                    }
                    Ok(_) => {
                        return fail(format!(
                            "cycle {cycle}: get_frame returned a fifth frame while all slots were leased"
                        ));
                    }
                }
            }
            let (held_seq, held_ts, held_main_hash, held_sub_hash) = {
                let Some(last) = held.last() else {
                    return fail(format!("cycle {cycle}: lease-saturation held no frames"));
                };
                (
                    last.seq(),
                    last.timestamp_ms(),
                    fnv1a64(last.main()),
                    fnv1a64(last.sub()),
                )
            };
            drop(held.remove(0));
            let frame = match vi.get_frame(Duration::from_secs(2)) {
                Ok(frame) => frame,
                Err(error) => {
                    return fail(format!(
                        "cycle {cycle}: lease-saturation {hold} after-release failed: {error}"
                    ));
                }
            };
            let mut check_previous = Some((held_seq, held_ts, held_main_hash, held_sub_hash));
            verify_frame(
                &frame,
                &format!("cycle {cycle}: lease-saturation {hold}"),
                expected_main,
                expected_sub,
                &mut check_previous,
            )?;
            previous = check_previous;
            drop(frame);
            drop(held);
        }
        vi.capture_off()?;
        for restart in 0..restarts {
            vi.capture_on()?;
            let frame = vi.get_frame(Duration::from_secs(2))?;
            verify_frame(
                &frame,
                &format!("cycle {cycle}: restart {restart}"),
                expected_main,
                expected_sub,
                &mut previous,
            )?;
            drop(frame);
            vi.capture_off()?;
        }
        drop(vi);
        let free = pool.free_bytes();
        let capacity = pool.capacity();
        println!("cycle {cycle}: pool free={free} capacity={capacity}");
        if free != capacity {
            return fail(format!(
                "cycle {cycle}: ION pool leak (free={free}, capacity={capacity})"
            ));
        }
    }
    Ok(())
}
