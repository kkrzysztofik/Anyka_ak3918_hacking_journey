// SPDX-License-Identifier: GPL-3.0-or-later
//! Direct `/dev/akpcm_cdev1` PCM capture.
//!
//! [`Ai`] owns one AI device and pulls PCM synchronously: it reads the
//! driver in full 2048-byte periods, buffers a pending byte slice, and turns
//! it into fixed-size frames with the vendor interval/size formula and
//! timestamp drift correction. No capture thread is spawned.
//!
//! # Startup data
//!
//! The vendor capture thread discards the first 360 ms of every ADC session
//! to hide startup settling. This type does not drop samples automatically;
//! callers feeding a live stream or a quality check should discard about
//! 360 ms of PCM after [`Ai::start`]. `audio_probe capture` does this.

use std::collections::VecDeque;
use std::io;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use crate::sys::pcm::{AI_DEVICE, DevPcm, PcmAccess, PcmParams, PcmPort};

use super::{AudioError, rate_matches};

const SAMPLE_BITS: u32 = 16;
/// The kernel exposes one AI period of 2048 bytes.
const PERIOD_BYTES: usize = 2048;
const PERIODS: u32 = 16;
const THRESHOLD: u32 = 2048;
const SAMPLE_BYTES: u64 = 2;
const POLL_INTERVAL: Duration = Duration::from_millis(10);
const MIN_RATE: u32 = 8000;
const MAX_RATE: u32 = 64_000;
const MIN_INTERVAL_MS: u16 = 10;
const MAX_INTERVAL_MS: u16 = 200;
const MAX_VOLUME: u8 = 8;
/// `SOURCE_ADC_MIC`; line-in is `SOURCE_ADC_LINEIN`.
const SOURCE_MIC: i32 = 2;
const SOURCE_LINE_IN: i32 = 4;
const SIGNAL_SRC_MUTE: i32 = 0;
/// `AKPCM_CPTRDEV_MIC`; line-in is `AKPCM_CPTRDEV_LI`.
const DEV_MIC: i32 = 1;
const DEV_LINE_IN: i32 = 2;

static AI_OWNER: AtomicBool = AtomicBool::new(false);

/// Process-wide exclusive owner of the AI device, matching the OSD session
/// pattern. The vendor multi-user shared handle is not ported.
struct AiOwner;

impl AiOwner {
    fn claim() -> Result<Self, AudioError> {
        AI_OWNER
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .map(|_| Self)
            .map_err(|_| AudioError::AiAlreadyOpen)
    }
}

impl Drop for AiOwner {
    fn drop(&mut self) {
        AI_OWNER.store(false, Ordering::Release);
    }
}

/// Microphone or line-in capture source.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InputSource {
    /// On-board ADC microphone.
    Mic,
    /// Line-in input.
    LineIn,
}

impl InputSource {
    fn source_value(self) -> i32 {
        match self {
            Self::Mic => SOURCE_MIC,
            Self::LineIn => SOURCE_LINE_IN,
        }
    }

    fn device_value(self) -> i32 {
        match self {
            Self::Mic => DEV_MIC,
            Self::LineIn => DEV_LINE_IN,
        }
    }
}

/// Capture configuration for [`Ai`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AiConfig {
    /// Capture rate in Hz, 8000..=64000.
    pub sample_rate: u32,
    /// Requested channel count, 1 or 2. The ADC captures mono; a stereo
    /// request duplicates each mono sample.
    pub channels: u8,
    /// Frame interval in milliseconds, 10..=200.
    pub frame_interval_ms: u16,
    /// Capture source.
    pub source: InputSource,
}

impl AiConfig {
    /// 100 ms frames from the microphone.
    pub fn new(sample_rate: u32, channels: u8) -> Self {
        Self {
            sample_rate,
            channels,
            frame_interval_ms: 100,
            source: InputSource::Mic,
        }
    }
}

/// One captured PCM frame with its end-of-frame timestamp.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PcmFrame {
    /// Little-endian 16-bit samples, duplicated per requested channel.
    pub data: Vec<i16>,
    /// End-of-frame device timestamp in milliseconds.
    pub timestamp_ms: u64,
}

/// Owns one AI capture device.
pub struct Ai {
    config: AiConfig,
    frame_bytes: usize,
    port: Box<dyn PcmPort>,
    started: bool,
    muted: bool,
    applied_source: Option<InputSource>,
    routing_incomplete: bool,
    pending: Vec<u8>,
    queue: VecDeque<PcmFrame>,
    previous_timestamp: Option<u64>,
    // Declared last so the owner releases after the device fd closes.
    owner: Option<AiOwner>,
}

impl Ai {
    /// Open the AI device and claim the process-wide capture owner.
    ///
    /// # Errors
    ///
    /// Returns [`AudioError::AiAlreadyOpen`] while another [`Ai`] is live,
    /// [`AudioError::UnsupportedRate`]/[`AudioError::UnsupportedChannels`]/
    /// [`AudioError::InvalidFrameInterval`] for an invalid config, or an I/O
    /// error when the device cannot be opened.
    pub fn open(config: AiConfig) -> Result<Self, AudioError> {
        validate(&config)?;
        let owner = AiOwner::claim()?;
        let port = DevPcm::open(AI_DEVICE, PcmAccess::Read)?;
        let mut ai = Self::with_port(Box::new(port), config)?;
        ai.owner = Some(owner);
        Ok(ai)
    }

    /// Test seam: validate `config` over an injected port without claiming
    /// the process owner.
    fn with_port(port: Box<dyn PcmPort>, config: AiConfig) -> Result<Self, AudioError> {
        validate(&config)?;
        Ok(Self {
            frame_bytes: frame_bytes(&config),
            config,
            port,
            started: false,
            muted: false,
            applied_source: None,
            routing_incomplete: false,
            pending: Vec::new(),
            queue: VecDeque::new(),
            previous_timestamp: None,
            owner: None,
        })
    }

    /// Select the capture source; a muted input sends nothing.
    ///
    /// # Errors
    ///
    /// Returns an I/O error when the source or device ioctl fails.
    pub fn set_source(&mut self, source: InputSource) -> Result<(), AudioError> {
        self.config.source = source;
        self.apply_source()
    }

    /// Set the driver gain; `0` mutes the ADC source, `1..=8` sets driver
    /// gain `volume - 1`.
    ///
    /// # Errors
    ///
    /// Returns [`AudioError::InvalidInputVolume`] when `volume > 8`, or an I/O
    /// error when a routing or gain ioctl fails. If the device selection fails
    /// after the source was unmuted, the next start or volume retry routes both
    /// again.
    pub fn set_volume(&mut self, volume: u8) -> Result<(), AudioError> {
        if volume > MAX_VOLUME {
            return Err(AudioError::InvalidInputVolume(volume));
        }
        if volume == 0 {
            self.port.set_sources(SIGNAL_SRC_MUTE)?;
            self.muted = true;
            self.applied_source = None;
            self.routing_incomplete = false;
            return Ok(());
        }
        if self.muted {
            self.port.set_sources(self.config.source.source_value())?;
            self.muted = false;
            self.applied_source = None;
            if let Err(error) = self.port.set_device(self.config.source.device_value()) {
                self.routing_incomplete = true;
                return Err(AudioError::Io(error));
            }
            self.applied_source = Some(self.config.source);
            self.routing_incomplete = false;
        } else if self.routing_incomplete {
            self.apply_source()?;
        }
        self.port.set_gain(i32::from(volume) - 1)?;
        Ok(())
    }

    /// Configure and start capture. Calling it while already started is a
    /// no-op.
    ///
    /// # Startup
    ///
    /// The vendor wrapper discards the first 360 ms after starting; this method
    /// does not. Callers feeding a live stream should discard about 360 ms of
    /// PCM after `start`.
    ///
    /// # Errors
    ///
    /// Returns [`AudioError::RateMismatch`] when the driver reports a rate more
    /// than 2% from the request, or an I/O error when configuration fails.
    pub fn start(&mut self) -> Result<(), AudioError> {
        if self.started {
            return Ok(());
        }
        self.apply_source()?;
        self.port.pause()?;
        let params = PcmParams {
            rate: self.config.sample_rate,
            // Vendor parity: send the requested count; the ADC stream is mono
            // and generate_frames duplicates it for a stereo request.
            channels: u32::from(self.config.channels),
            sample_bits: SAMPLE_BITS,
            period_bytes: PERIOD_BYTES as u32,
            periods: PERIODS,
            threshold: THRESHOLD,
            reserved: 0,
        };
        self.port.set_params(&params)?;
        self.port.prepare()?;
        let features = self.port.get_features()?;
        if !rate_matches(self.config.sample_rate, features.actual_rate) {
            return Err(AudioError::RateMismatch {
                requested: self.config.sample_rate,
                actual: features.actual_rate,
            });
        }
        self.port.pause()?;
        // The zero flags word keeps the vendor AEC/NR/AGC filters off.
        self.port.resume(Some(0))?;
        self.started = true;
        self.pending.clear();
        self.queue.clear();
        self.previous_timestamp = None;
        Ok(())
    }

    /// Pause capture and discard pending data. Calling it while stopped is a
    /// no-op.
    ///
    /// # Errors
    ///
    /// Returns an I/O error when the pause ioctl fails.
    pub fn stop(&mut self) -> Result<(), AudioError> {
        if !self.started {
            return Ok(());
        }
        self.port.pause()?;
        self.started = false;
        self.pending.clear();
        self.queue.clear();
        self.previous_timestamp = None;
        Ok(())
    }

    /// Reset the driver buffers and discard pending frames. The started
    /// state is not touched.
    ///
    /// # Errors
    ///
    /// Returns an I/O error when the reset ioctl fails.
    pub fn clear_buffer(&mut self) -> Result<(), AudioError> {
        self.port.reset()?;
        self.pending.clear();
        self.queue.clear();
        self.previous_timestamp = None;
        Ok(())
    }

    /// Read one frame, waiting up to `timeout` for data.
    ///
    /// `None` waits indefinitely; `Some(Duration::ZERO)` tries once and then
    /// times out. Pending bytes survive a timeout. Startup samples are returned
    /// as captured; see the module docs for the vendor's 360 ms discard.
    ///
    /// # Errors
    ///
    /// Returns [`AudioError::NotRunning`] before [`Ai::start`],
    /// [`AudioError::Timeout`] when `timeout` elapses, or an I/O error.
    pub fn read_frame(&mut self, timeout: Option<Duration>) -> Result<PcmFrame, AudioError> {
        if !self.started {
            return Err(AudioError::NotRunning);
        }
        if let Some(frame) = self.queue.pop_front() {
            return Ok(frame);
        }
        let started = Instant::now();
        loop {
            if self.pending.len() >= self.frame_bytes {
                self.generate_frames()?;
                if let Some(frame) = self.queue.pop_front() {
                    return Ok(frame);
                }
            }
            let available = self.port.data_length()?;
            if available >= PERIOD_BYTES as u64 {
                self.fill_period()?;
                continue;
            }
            match timeout {
                Some(limit) => {
                    let elapsed = started.elapsed();
                    if elapsed >= limit {
                        return Err(AudioError::Timeout);
                    }
                    thread::sleep(POLL_INTERVAL.min(limit - elapsed));
                }
                None => thread::sleep(POLL_INTERVAL),
            }
        }
    }
}

impl Drop for Ai {
    fn drop(&mut self) {
        if self.started {
            // Best effort: release the driver even if the pause ioctl fails.
            let _ = self.port.pause();
        }
    }
}

impl Ai {
    /// Send the configured source/device when unmuted and not yet applied.
    fn apply_source(&mut self) -> Result<(), AudioError> {
        if self.muted
            || (!self.routing_incomplete && self.applied_source == Some(self.config.source))
        {
            return Ok(());
        }
        self.port.set_sources(self.config.source.source_value())?;
        // The source is live even if device selection fails below; record that
        // routing is incomplete so the next call re-sends both ioctls.
        self.applied_source = None;
        self.routing_incomplete = true;
        self.port.set_device(self.config.source.device_value())?;
        self.applied_source = Some(self.config.source);
        self.routing_incomplete = false;
        Ok(())
    }

    /// Read one full driver period, retrying partial counts.
    fn fill_period(&mut self) -> Result<(), AudioError> {
        let mut filled = 0;
        while filled < PERIOD_BYTES {
            let start = self.pending.len();
            let want = PERIOD_BYTES - filled;
            self.pending.resize(start + want, 0);
            match self.port.read(&mut self.pending[start..]) {
                Ok(0) => {
                    self.pending.truncate(start);
                    return Err(AudioError::Io(io::Error::new(
                        io::ErrorKind::UnexpectedEof,
                        "PCM capture device returned no data",
                    )));
                }
                Ok(read) => {
                    self.pending.truncate(start + read);
                    filled += read;
                }
                Err(error) => {
                    self.pending.truncate(start);
                    return Err(AudioError::Io(error));
                }
            }
        }
        Ok(())
    }

    /// Turn pending bytes into whole frames with the vendor timestamp rule.
    fn generate_frames(&mut self) -> Result<(), AudioError> {
        let interval = u64::from(self.config.frame_interval_ms);
        while self.pending.len() >= self.frame_bytes {
            let remaining_after = self.pending.len() - self.frame_bytes;
            let timer = self.port.timer()?;
            let calc = timer.saturating_sub(bytes_to_duration_ms(
                remaining_after,
                self.config.sample_rate,
            ));
            let timestamp_ms = match self.previous_timestamp {
                Some(previous) => {
                    let deviation = calc.abs_diff(previous).abs_diff(interval);
                    if (1..10).contains(&deviation) {
                        previous + interval
                    } else {
                        calc
                    }
                }
                None => calc,
            };
            let mono: Vec<i16> = self.pending[..self.frame_bytes]
                .chunks_exact(2)
                .map(|pair| i16::from_le_bytes([pair[0], pair[1]]))
                .collect();
            let data = if self.config.channels == 2 {
                let mut stereo = Vec::with_capacity(mono.len() * 2);
                for sample in &mono {
                    stereo.push(*sample);
                    stereo.push(*sample);
                }
                stereo
            } else {
                mono
            };
            self.queue.push_back(PcmFrame { data, timestamp_ms });
            self.previous_timestamp = Some(timestamp_ms);
            self.pending.copy_within(self.frame_bytes.., 0);
            self.pending.truncate(self.pending.len() - self.frame_bytes);
        }
        Ok(())
    }
}

fn validate(config: &AiConfig) -> Result<(), AudioError> {
    if !(MIN_RATE..=MAX_RATE).contains(&config.sample_rate) {
        return Err(AudioError::UnsupportedRate(config.sample_rate));
    }
    if !(1..=2).contains(&config.channels) {
        return Err(AudioError::UnsupportedChannels(config.channels));
    }
    if !(MIN_INTERVAL_MS..=MAX_INTERVAL_MS).contains(&config.frame_interval_ms) {
        return Err(AudioError::InvalidFrameInterval(config.frame_interval_ms));
    }
    Ok(())
}

/// Vendor `calc_size_by_rate` with the hardware mono channel; odd byte
/// counts round up to keep whole 16-bit samples.
fn frame_bytes(config: &AiConfig) -> usize {
    let bytes =
        u64::from(config.sample_rate) * u64::from(config.frame_interval_ms) * SAMPLE_BYTES / 1000;
    let mut bytes = bytes as usize;
    if !bytes.is_multiple_of(2) {
        bytes += 1;
    }
    bytes
}

fn bytes_to_duration_ms(bytes: usize, rate: u32) -> u64 {
    1000 * bytes as u64 / (u64::from(rate) * SAMPLE_BYTES)
}

#[cfg(test)]
mod tests;
