// SPDX-License-Identifier: GPL-3.0-or-later
//! Encode synthetic YUV420 through the Hantro 8290 or capture real sensor
//! frames through the VENC service and write Annex B.
//!
//! Usage:
//!   venc_probe [output.h264] [frames]
//!   venc_probe --vi <sensor-config> <output-prefix> [cycles] [frames]

use std::env;
use std::error::Error;
use std::fmt;
use std::fs::{self, File};
use std::io::Write;
use std::path::Path;
use std::thread;
use std::time::{Duration, Instant};

use anyka_sdk::h264::job::EncoderConfig;
use anyka_sdk::h264::rc::RcConfig;
use anyka_sdk::isp::SensorCfg;
use anyka_sdk::sys::ion::IonPool;
use anyka_sdk::venc::hantro::{HantroDevice, HantroSession};
use anyka_sdk::venc::{EncoderSpec, VencService, VencStream, VideoChannel, output_buffer_bytes};
use anyka_sdk::vi::{ChannelAttr, Rect, Resolution, Vi};

const MAIN_WIDTH: u32 = 1280;
const MAIN_HEIGHT: u32 = 720;
const SUB_WIDTH: u32 = 640;
const SUB_HEIGHT: u32 = 360;
const FPS: u32 = 25;
const MAIN_BITRATE: u32 = 2_000_000;
const SUB_BITRATE: u32 = 500_000;
const MIN_CAMERA_FRAMES: u32 = 12;

const USAGE: &str = "usage: venc_probe [output.h264] [frames]\n       venc_probe --vi <sensor-config> <output-prefix> [cycles] [frames]";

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

#[derive(Default)]
struct StreamStats {
    frames: u32,
    bytes: u64,
    intra: u32,
}

fn main() -> Result<(), Box<dyn Error>> {
    let mut args = env::args().skip(1).peekable();
    if args.peek().map(String::as_str) == Some("--vi") {
        args.next();
        return camera_mode(args);
    }
    synthetic_mode(args)
}

fn synthetic_mode(mut args: impl Iterator<Item = String>) -> Result<(), Box<dyn Error>> {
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
    let output_size = output_buffer_bytes(&video);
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

fn camera_mode(mut args: impl Iterator<Item = String>) -> Result<(), Box<dyn Error>> {
    let Some(sensor_config) = args.next() else {
        return fail(USAGE);
    };
    let Some(prefix) = args.next() else {
        return fail(USAGE);
    };
    let cycles = match args.next() {
        Some(value) => value.parse::<u32>()?,
        None => 1,
    };
    let frames = match args.next() {
        Some(value) => value.parse::<u32>()?,
        None => 50,
    };
    if args.next().is_some() {
        return fail(USAGE);
    }
    if cycles == 0 {
        return fail("cycles must be greater than zero");
    }
    if frames < MIN_CAMERA_FRAMES {
        return fail(format!(
            "frames must be at least {MIN_CAMERA_FRAMES} to exercise controls"
        ));
    }

    let cfg = SensorCfg::load(Path::new(&sensor_config))?;
    println!(
        "config: {} (sensor 0x{:04x}, style {})",
        cfg.source().display(),
        cfg.sensor_id(),
        cfg.style_id()
    );

    let main_path = format!("{prefix}-main.h264");
    let sub_path = format!("{prefix}-sub.h264");
    let mut main_file = File::create(&main_path)?;
    let mut sub_file = File::create(&sub_path)?;
    let pool = IonPool::new()?;
    let capacity = pool.capacity();
    let baseline = pool.free_bytes();
    println!("ion: free={baseline} capacity={capacity}");

    let main_rc = RcConfig {
        width: MAIN_WIDTH,
        height: MAIN_HEIGHT,
        bitrate: MAIN_BITRATE,
        fps_num: FPS,
        fps_den: 1,
        gop_len: 50,
        frame_rc: true,
        cbr: true,
        ..RcConfig::default()
    };
    let sub_rc = RcConfig {
        width: SUB_WIDTH,
        height: SUB_HEIGHT,
        bitrate: SUB_BITRATE,
        fps_num: FPS,
        fps_den: 1,
        gop_len: 50,
        frame_rc: true,
        cbr: true,
        ..RcConfig::default()
    };
    let main_spec = EncoderSpec {
        channel: VideoChannel::Main,
        video: EncoderConfig {
            width: MAIN_WIDTH,
            height: MAIN_HEIGHT,
            ..EncoderConfig::default()
        },
        rc: main_rc,
    };
    let sub_spec = EncoderSpec {
        channel: VideoChannel::Sub,
        video: EncoderConfig {
            width: SUB_WIDTH,
            height: SUB_HEIGHT,
            ..EncoderConfig::default()
        },
        rc: sub_rc,
    };
    let valid_main_rc = RcConfig {
        bitrate: 1_500_000,
        gop_len: 12,
        ..main_rc
    };
    let invalid_main_rc = RcConfig {
        fps_num: 0,
        ..main_rc
    };

    for cycle in 0..cycles {
        let mut vi = Vi::open(&cfg, pool.clone())?;
        let sensor = vi.sensor_resolution()?;
        if sensor.width < MAIN_WIDTH || sensor.height < MAIN_HEIGHT {
            return fail(format!(
                "cycle {cycle}: sensor {}x{} is smaller than main {MAIN_WIDTH}x{MAIN_HEIGHT}",
                sensor.width, sensor.height
            ));
        }
        vi.set_channel_attr(ChannelAttr {
            crop: Rect {
                left: 0,
                top: 0,
                width: sensor.width,
                height: sensor.height,
            },
            main: Resolution {
                width: MAIN_WIDTH,
                height: MAIN_HEIGHT,
            },
            sub: Resolution {
                width: SUB_WIDTH,
                height: SUB_HEIGHT,
            },
        })?;
        let (mut service, streams) =
            VencService::start(vi, pool.clone(), vec![main_spec, sub_spec])?;
        let mut streams = streams.into_iter();
        let (main_stream, sub_stream) = match (streams.next(), streams.next(), streams.next()) {
            (Some(main_stream), Some(sub_stream), None) => (main_stream, sub_stream),
            _ => return fail(format!("cycle {cycle}: service did not return two streams")),
        };

        let mut main_stats = StreamStats::default();
        let mut sub_stats = StreamStats::default();
        let mut main_watch: Option<u32> = None;
        let mut sub_watch: Option<u32> = None;
        let mut intra_requested = false;
        let mut reconfigured = false;
        // Stay well below the initial 50-frame GOP boundary so a normal IDR
        // cannot satisfy the forced-intra check, and leave room for the
        // output queue plus in-flight encode backlog.
        let control_at = (frames / 8).clamp(1, 5);
        let timeout = Duration::from_secs(u64::from(frames).saturating_mul(2).max(10));
        let started = Instant::now();
        while main_stats.frames < frames || sub_stats.frames < frames {
            if started.elapsed() > timeout {
                return fail(format!(
                    "cycle {cycle}: timed out waiting for frames (main={}, sub={})",
                    main_stats.frames, sub_stats.frames
                ));
            }
            let mut progressed = false;
            progressed |= drain_ready(
                &main_stream,
                &mut main_file,
                "main",
                cycle,
                &mut main_stats,
                frames,
                &mut main_watch,
            )?;
            progressed |= drain_ready(
                &sub_stream,
                &mut sub_file,
                "sub",
                cycle,
                &mut sub_stats,
                frames,
                &mut sub_watch,
            )?;
            if !intra_requested
                && main_stats.frames >= control_at
                && main_stats.frames + 6 <= frames
            {
                main_stream.request_intra()?;
                main_watch = Some(5);
                intra_requested = true;
                println!(
                    "cycle {cycle}: main request_intra queued after frame {}",
                    main_stats.frames
                );
            }
            if intra_requested && main_watch.is_none() && !reconfigured {
                main_stream.reconfigure(valid_main_rc)?;
                println!("cycle {cycle}: main reconfigure accepted (bitrate=1500000 gop=12)");
                match main_stream.reconfigure(invalid_main_rc) {
                    Ok(()) => {
                        return fail(format!("cycle {cycle}: invalid reconfigure was accepted"));
                    }
                    Err(error) => {
                        println!("cycle {cycle}: main rejected reconfigure as expected: {error}")
                    }
                }
                reconfigured = true;
            }
            if !progressed {
                thread::sleep(Duration::from_millis(1));
            }
        }
        if !intra_requested {
            return fail(format!("cycle {cycle}: intra request was not exercised"));
        }
        if main_watch.is_some() {
            return fail(format!(
                "cycle {cycle}: intra request was not satisfied before frame limit"
            ));
        }
        if !reconfigured {
            return fail(format!("cycle {cycle}: controls were not exercised"));
        }
        main_file.flush()?;
        sub_file.flush()?;
        print_worker_scheduling(cycle);
        let main_bytes = main_stats.bytes;
        let sub_bytes = sub_stats.bytes;
        let main_intra = main_stats.intra;
        let sub_intra = sub_stats.intra;
        service.stop()?;
        let main_drops = main_stream.dropped_frames();
        let sub_drops = sub_stream.dropped_frames();
        drop(main_stream);
        drop(sub_stream);
        drop(service);
        let free = pool.free_bytes();
        println!(
            "cycle {cycle}: main frames={} bytes={main_bytes} intra={main_intra} drops={main_drops}; sub frames={} bytes={sub_bytes} intra={sub_intra} drops={sub_drops}; ion free={free} capacity={capacity} baseline={baseline}",
            main_stats.frames, sub_stats.frames
        );
        if free != baseline {
            return fail(format!(
                "cycle {cycle}: ION leak detected (free={free} baseline={baseline})"
            ));
        }
        if main_drops != 0 || sub_drops != 0 {
            return fail(format!(
                "cycle {cycle}: dropped frames (main={main_drops} sub={sub_drops})"
            ));
        }
    }
    println!("wrote {main_path} and {sub_path}");
    Ok(())
}

fn print_worker_scheduling(cycle: u32) {
    let Ok(tasks) = fs::read_dir("/proc/self/task") else {
        println!("cycle {cycle}: worker scheduling unavailable (/proc/self/task)");
        return;
    };
    let mut found = false;
    for task in tasks.flatten() {
        let tid = task.file_name();
        let comm = fs::read_to_string(task.path().join("comm")).unwrap_or_default();
        let name = comm.trim();
        if name != "venc-capture" && name != "venc-encode" {
            continue;
        }
        let Ok(stat) = fs::read_to_string(task.path().join("stat")) else {
            continue;
        };
        let Some(close) = stat.rfind(')') else {
            continue;
        };
        let fields: Vec<&str> = stat[close + 1..].split_whitespace().collect();
        let rt_priority = fields.get(37).and_then(|value| value.parse::<i64>().ok());
        let policy = fields.get(38).and_then(|value| value.parse::<i32>().ok());
        let policy_name = match policy {
            Some(0) => "SCHED_OTHER",
            Some(1) => "SCHED_FIFO",
            Some(2) => "SCHED_RR",
            Some(3) => "SCHED_BATCH",
            Some(5) => "SCHED_IDLE",
            _ => "unknown",
        };
        println!(
            "cycle {cycle}: worker {name} tid={} policy={} ({policy_name}) rt_priority={}",
            tid.to_string_lossy(),
            policy.map_or_else(|| "?".to_string(), |value| value.to_string()),
            rt_priority.map_or_else(|| "?".to_string(), |value| value.to_string()),
        );
        found = true;
    }
    if !found {
        println!("cycle {cycle}: worker scheduling unavailable (threads not found)");
    }
}

fn drain_ready(
    stream: &VencStream,
    file: &mut File,
    label: &str,
    cycle: u32,
    stats: &mut StreamStats,
    limit: u32,
    intra_watch: &mut Option<u32>,
) -> Result<bool, Box<dyn Error>> {
    let mut progressed = false;
    while let Some(frame) = stream.try_recv()? {
        progressed = true;
        if stats.frames >= limit {
            // Keep draining past the requested count so a full queue on a
            // finished stream cannot block the encode worker for the other.
            continue;
        }
        let data = frame.data();
        file.write_all(data)?;
        stats.frames += 1;
        stats.bytes += data.len() as u64;
        if frame.is_intra() {
            stats.intra += 1;
        }
        if let Some(remaining) = intra_watch.as_mut() {
            if frame.is_intra() {
                println!(
                    "cycle {cycle} {label}: intra request satisfied at frame {}",
                    stats.frames
                );
                *intra_watch = None;
            } else if *remaining == 0 {
                return fail(format!(
                    "cycle {cycle} {label}: intra request not honored by frame {}",
                    stats.frames
                ));
            } else {
                *remaining -= 1;
            }
        }
        println!(
            "cycle {cycle} {label} frame={} bytes={} intra={} seq={} ts_ms={}",
            stats.frames,
            data.len(),
            frame.is_intra(),
            frame.sequence(),
            frame.timestamp_ms()
        );
    }
    Ok(progressed)
}
