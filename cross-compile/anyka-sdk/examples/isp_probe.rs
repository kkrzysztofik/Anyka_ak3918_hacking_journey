// SPDX-License-Identifier: GPL-3.0-or-later
//! Exercise the daemon ISP surface on the camera: effect set/clamp,
//! BLC, MWB, WB type, AE/AWB statistics, power-line frequency, style id,
//! flip/mirror, and the day/night switch, then verify the ION pool is
//! fully freed after the VI session closes.
//!
//! Usage: isp_probe [sensor-config] [cycles]
//!
//! Defaults: sensor-config /data/sensor, cycles 1. Every cycle opens a
//! fresh VI session and restores all state it changes: effects return to
//! 0, BLC to level 0, WB type to auto, power frequency to 50 Hz, the
//! `/etc/jffs2/styleId` byte to its original value (skipped when the
//! file is absent, never created), flip/mirror to false/false, and the
//! day/night mode back to day even when a later step fails.

use std::env;
use std::error::Error;
use std::fmt;
use std::fs;
use std::path::Path;
use std::thread;
use std::time::Duration;

use anyka_sdk::isp::{IspEffect, SensorCfg};
use anyka_sdk::sys::ion::IonPool;
use anyka_sdk::vi::{ChannelAttr, Rect, Resolution, Vi, ViError};

const MAIN_WIDTH: u32 = 1280;
const MAIN_HEIGHT: u32 = 720;
const SUB_WIDTH: u32 = 640;
const SUB_HEIGHT: u32 = 360;
/// Frames consumed after `capture_on` so AE/AWB statistics populate.
const WARMUP_FRAMES: u32 = 3;
/// AE-derived readings can lag convergence; retry before failing.
const AE_READ_ATTEMPTS: u32 = 5;
const AE_READ_RETRY_DELAY: Duration = Duration::from_millis(200);
/// The binary style-id file the SDK writes through `Vi::set_isp_style_id`.
const STYLE_ID_PATH: &str = "/etc/jffs2/styleId";
/// Red/blue gain offsets inside the raw 12-byte AK_ISP_MWB_ATTR (vendor
/// layout: r/g/b u16 gains, then r/g/b i16 offsets), little-endian.
const MWB_R_GAIN_OFFSET: usize = 0;
const MWB_B_GAIN_OFFSET: usize = 4;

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

/// Little-endian u16 at `at` inside a raw vendor attribute payload.
fn le_u16_at(bytes: &[u8], at: usize) -> Result<u16, String> {
    let Some(slice) = bytes.get(at..at + 2) else {
        return Err(format!("attribute is too short for the u16 at offset {at}"));
    };
    Ok(u16::from_le_bytes([slice[0], slice[1]]))
}

/// Reads an AE-derived value, retrying briefly while the ISP converges.
fn read_with_retry<T>(
    label: &str,
    mut read: impl FnMut() -> Result<T, ViError>,
) -> Result<T, String> {
    let mut last_error = String::from("no attempt was made");
    for attempt in 1..=AE_READ_ATTEMPTS {
        match read() {
            Ok(value) => return Ok(value),
            Err(error) => {
                last_error = error.to_string();
                if attempt < AE_READ_ATTEMPTS {
                    thread::sleep(AE_READ_RETRY_DELAY);
                }
            }
        }
    }
    Err(format!(
        "{label} unavailable after {AE_READ_ATTEMPTS} attempts: {last_error}"
    ))
}

/// State cleanup must honor on every exit path of one cycle.
#[derive(Default)]
struct CycleState {
    /// The night subfile is active; cleanup must switch back to day.
    night_active: bool,
    /// Original `/etc/jffs2/styleId` byte; cleanup restores it.
    style_original: Option<u8>,
}

/// Writes a different style id only when the file already exists, records
/// the original byte for cleanup, and never creates the file.
fn exercise_style_id(vi: &Vi, cycle: u32, state: &mut CycleState) -> Result<String, String> {
    let bytes = match fs::read(STYLE_ID_PATH) {
        Ok(bytes) => bytes,
        Err(error) => {
            println!(
                "cycle {cycle}: style id: skipped (cannot read {STYLE_ID_PATH}: {error}); not writing"
            );
            return Ok("style=skipped".to_string());
        }
    };
    let Some(original) = bytes.first().copied() else {
        println!("cycle {cycle}: style id: skipped ({STYLE_ID_PATH} is empty); not writing");
        return Ok("style=skipped".to_string());
    };
    // A different value inside the daemon's 0..=2 range; the SDK only
    // guarantees the single-byte round trip, so restoring any original
    // byte value works through the same method.
    let trial = if original <= 2 { (original + 1) % 3 } else { 1 };
    state.style_original = Some(original);
    vi.set_isp_style_id(i32::from(trial))
        .map_err(|error| format!("style id write {trial} failed: {error}"))?;
    println!("cycle {cycle}: style id: wrote {trial}; original {original} restored by cleanup");
    Ok(format!("style={original}->{trial}->restore"))
}

/// Runs every ISP step of one cycle; the summary string becomes the
/// per-cycle result line. Mutations are restored here or by cleanup.
fn exercise(vi: &mut Vi, cycle: u32, state: &mut CycleState) -> Result<String, String> {
    // Effects at safe in-range values, each restored to 0.
    let effects = [
        ("hue", IspEffect::Hue),
        ("brightness", IspEffect::Brightness),
        ("saturation", IspEffect::Saturation),
        ("contrast", IspEffect::Contrast),
        ("sharpness", IspEffect::Sharpness),
        ("wdr", IspEffect::Wdr),
    ];
    for (name, effect) in effects {
        vi.set_isp_effect(effect, 25)
            .map_err(|error| format!("effect {name} set 25 failed: {error}"))?;
        vi.set_isp_effect(effect, -25)
            .map_err(|error| format!("effect {name} set -25 failed: {error}"))?;
        vi.set_isp_effect(effect, 0)
            .map_err(|error| format!("effect {name} restore 0 failed: {error}"))?;
    }
    println!("cycle {cycle}: effects: 6 set 25/-25, restored 0");
    // An out-of-range value must be rejected by the SDK, not the probe.
    match vi.set_isp_effect(IspEffect::Hue, 51) {
        Err(error) => println!("cycle {cycle}: effect hue out-of-range 51 rejected: {error}"),
        Ok(()) => return Err("effect hue 51 unexpectedly accepted".to_string()),
    }

    // BLC: manual level then restore 0, reporting raw attribute lengths.
    let blc_before = vi
        .get_isp_blc()
        .map_err(|error| format!("BLC get failed: {error}"))?;
    vi.set_isp_blc(30)
        .map_err(|error| format!("BLC set 30 failed: {error}"))?;
    let blc_manual = vi
        .get_isp_blc()
        .map_err(|error| format!("BLC get failed: {error}"))?;
    vi.set_isp_blc(0)
        .map_err(|error| format!("BLC restore 0 failed: {error}"))?;
    println!(
        "cycle {cycle}: blc: len {} manual {} restored level 0",
        blc_before.len(),
        blc_manual.len()
    );

    // MWB: preserve the current red/blue gains (read-modify-write keeps
    // the green gain and offsets), reporting the raw attribute length.
    let mwb = vi
        .get_isp_mwb()
        .map_err(|error| format!("MWB get failed: {error}"))?;
    let r_gain = le_u16_at(&mwb, MWB_R_GAIN_OFFSET)?;
    let b_gain = le_u16_at(&mwb, MWB_B_GAIN_OFFSET)?;
    vi.set_isp_mwb_gains(r_gain, b_gain)
        .map_err(|error| format!("MWB set failed: {error}"))?;
    let mwb_after = vi
        .get_isp_mwb()
        .map_err(|error| format!("MWB get failed: {error}"))?;
    println!(
        "cycle {cycle}: mwb: len {} gains r={r_gain} b={b_gain} preserved, after len {}",
        mwb.len(),
        mwb_after.len()
    );

    // WB type: manual then restore auto. The SDK has no WB-type getter and
    // the camera starts in auto, so auto is the safe restore.
    vi.set_isp_wb_type(0)
        .map_err(|error| format!("WB type manual failed: {error}"))?;
    vi.set_isp_wb_type(1)
        .map_err(|error| format!("WB type auto restore failed: {error}"))?;
    println!("cycle {cycle}: wb_type: manual 0 -> auto 1 restored");

    // AE/AWB statistics after the warmup frames populated them.
    let ae_luma = read_with_retry("AE luma", || vi.isp_ae_luma())?;
    let lum_factor = read_with_retry("lum factor", || vi.isp_lum_factor())?;
    let ae_attr = read_with_retry("AE attr", || vi.isp_ae_attr())?;
    let awb = read_with_retry("AWB stat", || vi.isp_awb_stat())?;
    let ae_run_info = read_with_retry("AE run info", || vi.isp_ae_run_info())?;

    // Power-line frequency: exercise 60 Hz, restore the 50 Hz default.
    vi.set_isp_power_hz(60)
        .map_err(|error| format!("power Hz 60 failed: {error}"))?;
    vi.set_isp_power_hz(50)
        .map_err(|error| format!("power Hz 50 restore failed: {error}"))?;

    let style = exercise_style_id(vi, cycle, state)?;

    // Flip/mirror: exercise both, restore the C daemon's startup state.
    vi.set_flip_mirror(true, true)
        .map_err(|error| format!("flip/mirror set failed: {error}"))?;
    vi.set_flip_mirror(false, false)
        .map_err(|error| format!("flip/mirror restore failed: {error}"))?;

    // Day/night: switch to night; cleanup restores day on every path.
    // Mark the attempt before the call so a partial switch is rolled back.
    state.night_active = true;
    vi.set_day_night_mode(true)
        .map_err(|error| format!("day/night night switch failed: {error}"))?;
    vi.get_frame(Duration::from_secs(2))
        .map_err(|error| format!("night-mode frame failed: {error}"))?;
    println!("cycle {cycle}: day/night: night captured, one frame ok; day restore by cleanup");

    let awb_values = awb.iter().map(i32::to_string).collect::<Vec<_>>().join(",");
    Ok(format!(
        "OK ae_luma={ae_luma} lum_factor={lum_factor} ae_attr_len={} awb=[{awb_values}] ae_run_info_len={} blc_len={}/{} mwb_len={}/{} mwb_gains={r_gain}/{b_gain} wb=0->1 power=60->50 {style} flip_mirror=true,true->false,false day_night=night->day",
        ae_attr.len(),
        ae_run_info.len(),
        blc_before.len(),
        blc_manual.len(),
        mwb.len(),
        mwb_after.len()
    ))
}

/// One full VI session followed by the ION leak check, so the check runs
/// on every exit path including a failed open or capture setup.
fn run_cycle(cfg: &SensorCfg, pool: &IonPool, cycle: u32) -> Result<(), Box<dyn Error>> {
    let outcome = run_cycle_inner(cfg, pool, cycle);
    let free = pool.free_bytes();
    let capacity = pool.capacity();
    println!("cycle {cycle}: pool free={free} capacity={capacity}");
    if free == capacity {
        return outcome;
    }
    let leak = format!("ION pool leak (free={free}, capacity={capacity})");
    match outcome {
        Ok(()) => fail(format!("cycle {cycle}: {leak}")),
        Err(error) => fail(format!("cycle {cycle}: {error}; {leak}")),
    }
}

/// Configure, capture, exercise, then restore and release on every exit
/// path.
fn run_cycle_inner(cfg: &SensorCfg, pool: &IonPool, cycle: u32) -> Result<(), Box<dyn Error>> {
    let mut vi = Vi::open(cfg, pool.clone())?;
    for diagnostic in vi.isp_diagnostics() {
        println!(
            "cycle {cycle}: isp diagnostic module={} command=0x{:08x} errno={}",
            diagnostic.module_id, diagnostic.command, diagnostic.errno
        );
    }
    let sensor = vi.sensor_resolution()?;
    println!("cycle {cycle}: sensor {}x{}", sensor.width, sensor.height);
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
    vi.capture_on()?;
    for _ in 0..WARMUP_FRAMES {
        vi.get_frame(Duration::from_secs(2))?;
    }

    let mut state = CycleState::default();
    let outcome = exercise(&mut vi, cycle, &mut state);

    // Restore and release on every exit path, even after a failed step.
    let mut problems: Vec<String> = Vec::new();
    if state.night_active
        && let Err(error) = vi.set_day_night_mode(false)
    {
        problems.push(format!("day/night restore failed: {error}"));
    }
    if let Some(original) = state.style_original
        && let Err(error) = vi.set_isp_style_id(i32::from(original))
    {
        problems.push(format!("style id restore failed: {error}"));
    }
    if let Err(error) = vi.capture_off() {
        problems.push(format!("capture_off failed: {error}"));
    }
    drop(vi);

    match outcome {
        Ok(summary) if problems.is_empty() => {
            println!("cycle {cycle}: {summary}");
            Ok(())
        }
        Ok(summary) => fail(format!(
            "cycle {cycle}: {summary}; cleanup failed: {}",
            problems.join("; ")
        )),
        Err(message) if problems.is_empty() => fail(format!("cycle {cycle}: {message}")),
        Err(message) => fail(format!(
            "cycle {cycle}: {message}; cleanup failed: {}",
            problems.join("; ")
        )),
    }
}

fn main() -> Result<(), Box<dyn Error>> {
    let mut args = env::args().skip(1);
    let config_path = args.next().unwrap_or_else(|| "/data/sensor".to_string());
    let cycles = match args.next() {
        Some(value) => value.parse::<u32>()?,
        None => 1,
    };
    if cycles == 0 {
        return fail("cycles must be greater than zero");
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
        run_cycle(&cfg, &pool, cycle)?;
    }
    Ok(())
}
