// SPDX-License-Identifier: GPL-3.0-or-later
//! Exercise the OSD session on the camera: draw a static label and a
//! timestamp on both channels, then capture raw I420 frames for each OSD
//! state so the overlay can be verified offline with ffmpeg.
//!
//! Usage:
//!   osd_probe [sensor-config] [output-prefix] [frames]
//!
//! Defaults: sensor-config /data/sensor, output-prefix /tmp/osd_probe,
//! frames 25. For every OSD state the probe discards two frames, then
//! captures `frames` frames and writes the last one, so the ISP has
//! certainly composited the overlay before the frame is recorded.

use std::env;
use std::error::Error;
use std::fmt;
use std::fs::File;
use std::io::Write;
use std::path::Path;
use std::time::Duration;

use anyka_sdk::isp::SensorCfg;
use anyka_sdk::osd::{Font, Osd, OsdChannel, OsdStyle};
use anyka_sdk::sys::ion::IonPool;
use anyka_sdk::vi::{ChannelAttr, Rect, Resolution, Vi};

const MAIN_WIDTH: u32 = 1280;
const MAIN_HEIGHT: u32 = 720;
const SUB_WIDTH: u32 = 640;
const SUB_HEIGHT: u32 = 360;
const FONT_PATH: &str = "/usr/local/ak_font_16.bin";
const FONT_SIZE: u16 = 16;
const LABEL: &str = "OSD PROBE";
const TIMESTAMP_ON: &str = "2027-01-02 00:00:00";
const TIMESTAMP_UPDATE: &str = "2027-01-02 00:00:01";
const DEFAULT_SENSOR_CONFIG: &str = "/data/sensor";
const DEFAULT_PREFIX: &str = "/tmp/osd_probe";
const DEFAULT_FRAMES: u32 = 25;
// Low-light auto-exposure can stretch the frame interval well past 15 fps;
// the timeout only fails a genuinely stalled stream.
const FRAME_TIMEOUT: Duration = Duration::from_secs(15);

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

/// Converts ASCII text to glyph codes, mapping non-ASCII bytes to '?'.
fn ascii_glyphs(text: &str) -> Vec<u16> {
    text.bytes()
        .map(|byte| u16::from(if byte < 0x80 { byte } else { b'?' }))
        .collect()
}

fn channel_name(channel: OsdChannel) -> &'static str {
    match channel {
        OsdChannel::Main => "main",
        OsdChannel::Sub => "sub",
    }
}

/// Draws the static label at the upper left and the timestamp at the
/// lower right of the channel canvas.
fn draw_strings(
    osd: &mut Osd,
    channel: OsdChannel,
    dims: Resolution,
    glyph_height: u32,
    advance: u32,
    timestamp: &str,
) -> Result<(), Box<dyn Error>> {
    let label = ascii_glyphs(LABEL);
    let stamp = ascii_glyphs(timestamp);
    let stamp_width = stamp.len() as u64 * u64::from(advance);
    let stamp_x = u64::from(dims.width).saturating_sub(stamp_width) as i32;
    let stamp_y = dims.height.saturating_sub(glyph_height) as i32;
    osd.draw_str(channel, glyph_height as i32, 0, &label)?;
    osd.draw_str(channel, stamp_x, stamp_y, &stamp)?;
    Ok(())
}

/// Discards two frames, captures `frames` frames, and writes the last
/// one as raw I420 for both channels of the given OSD state.
fn capture_label(
    vi: &mut Vi,
    prefix: &str,
    label: &str,
    frames: u32,
) -> Result<(), Box<dyn Error>> {
    for _ in 0..2 {
        vi.get_frame(FRAME_TIMEOUT)?;
    }
    let mut frame = None;
    for _ in 0..frames {
        frame = Some(vi.get_frame(FRAME_TIMEOUT)?);
    }
    let Some(frame) = frame else {
        return fail("frames must be greater than zero");
    };
    for channel in [OsdChannel::Main, OsdChannel::Sub] {
        let name = channel_name(channel);
        let data = match channel {
            OsdChannel::Main => frame.main(),
            OsdChannel::Sub => frame.sub(),
        };
        let path = format!("{prefix}-{name}-{label}.i420");
        let mut file = File::create(&path)?;
        file.write_all(data)?;
        file.flush()?;
        println!(
            "{label} {name}: seq={} ts={}ms bytes={} -> {path}",
            frame.seq(),
            frame.timestamp_ms(),
            data.len()
        );
    }
    Ok(())
}

fn main() -> Result<(), Box<dyn Error>> {
    let mut args = env::args().skip(1);
    let sensor_config = match args.next() {
        Some(value) => value,
        None => DEFAULT_SENSOR_CONFIG.to_string(),
    };
    let prefix = match args.next() {
        Some(value) => value,
        None => DEFAULT_PREFIX.to_string(),
    };
    let frames = match args.next() {
        Some(value) => value.parse::<u32>()?,
        None => DEFAULT_FRAMES,
    };
    if args.next().is_some() {
        return fail("usage: osd_probe [sensor-config] [output-prefix] [frames]");
    }
    if frames == 0 {
        return fail("frames must be greater than zero");
    }

    let cfg = SensorCfg::load(Path::new(&sensor_config))?;
    println!(
        "config: {} (sensor 0x{:04x}, style {})",
        cfg.source().display(),
        cfg.sensor_id(),
        cfg.style_id()
    );

    let pool = IonPool::new()?;
    let capacity = pool.capacity();
    let baseline = pool.free_bytes();
    println!("ion: free={baseline} capacity={capacity}");

    let mut vi = Vi::open(&cfg, pool.clone())?;
    let sensor = vi.sensor_resolution()?;
    if sensor.width < MAIN_WIDTH || sensor.height < MAIN_HEIGHT {
        return fail(format!(
            "sensor {}x{} is smaller than main {MAIN_WIDTH}x{MAIN_HEIGHT}",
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
    vi.capture_on()?;

    let font = Font::load(Path::new(FONT_PATH), FONT_SIZE)?;
    // Glyph metrics are per channel; read them before the font moves
    // into the OSD session.
    let mut metrics = [(0u32, 0u32); 2];
    for (index, channel) in [OsdChannel::Main, OsdChannel::Sub].into_iter().enumerate() {
        metrics[index] = (font.glyph_height(channel), font.advance(channel));
    }
    let main_res = Resolution {
        width: MAIN_WIDTH,
        height: MAIN_HEIGHT,
    };
    let sub_res = Resolution {
        width: SUB_WIDTH,
        height: SUB_HEIGHT,
    };
    let mut osd = Osd::open(pool.clone(), font, main_res, sub_res, &vi)?;
    let mut dims = [Resolution {
        width: 0,
        height: 0,
    }; 2];
    for (index, channel) in [OsdChannel::Main, OsdChannel::Sub].into_iter().enumerate() {
        dims[index] = osd.channel_dims(channel)?;
        println!(
            "channel {name}: canvas {width}x{height}",
            name = channel_name(channel),
            width = dims[index].width,
            height = dims[index].height,
        );
    }
    println!("ion after osd open: free={}", pool.free_bytes());

    osd.set_style(OsdStyle {
        foreground: 1,
        background: 2,
        edge: 2,
        alpha: 80,
    })?;
    for (index, channel) in [OsdChannel::Main, OsdChannel::Sub].into_iter().enumerate() {
        osd.set_rect(channel, 0, 0, dims[index].width, dims[index].height)?;
    }
    println!("ion after rect set: free={}", pool.free_bytes());
    // Static label plus timestamp on both channels.
    for (index, channel) in [OsdChannel::Main, OsdChannel::Sub].into_iter().enumerate() {
        let (glyph_height, advance) = metrics[index];
        draw_strings(
            &mut osd,
            channel,
            dims[index],
            glyph_height,
            advance,
            TIMESTAMP_ON,
        )?;
    }
    capture_label(&mut vi, &prefix, "on", frames)?;

    // Redraw the timestamp one second later.
    for (index, channel) in [OsdChannel::Main, OsdChannel::Sub].into_iter().enumerate() {
        let (glyph_height, advance) = metrics[index];
        draw_strings(
            &mut osd,
            channel,
            dims[index],
            glyph_height,
            advance,
            TIMESTAMP_UPDATE,
        )?;
    }
    capture_label(&mut vi, &prefix, "update", frames)?;

    // Disable both channels.
    for channel in [OsdChannel::Main, OsdChannel::Sub] {
        osd.set_enabled(channel, false)?;
    }
    capture_label(&mut vi, &prefix, "off", frames)?;

    // Re-enable and redraw.
    for channel in [OsdChannel::Main, OsdChannel::Sub] {
        osd.set_enabled(channel, true)?;
    }
    for (index, channel) in [OsdChannel::Main, OsdChannel::Sub].into_iter().enumerate() {
        let (glyph_height, advance) = metrics[index];
        draw_strings(
            &mut osd,
            channel,
            dims[index],
            glyph_height,
            advance,
            TIMESTAMP_UPDATE,
        )?;
    }
    capture_label(&mut vi, &prefix, "reenable", frames)?;

    // Drop the OSD while capture is still active: the ISP applies OSD
    // disable updates on a frame interrupt. The VI drop that follows then
    // stops capture. Release every ION user and verify the baseline.
    drop(osd);
    drop(vi);
    let free = pool.free_bytes();
    println!("ion after drop: free={free} capacity={capacity} baseline={baseline}");
    if free != baseline {
        return fail(format!(
            "ION free bytes did not return to baseline: {free} != {baseline}"
        ));
    }
    Ok(())
}
