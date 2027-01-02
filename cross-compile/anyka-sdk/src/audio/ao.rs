// SPDX-License-Identifier: GPL-3.0-or-later
//! Direct `/dev/akpcm_cdev0` PCM playback.
//!
//! [`Ao`] owns one AO playback device. The DAC is always configured as
//! 16-bit stereo with 4096-byte periods; mono input is duplicated to both
//! channels before it is written. The driver is configured lazily on the
//! first [`Ao::write_pcm`] call and the vendor play-status state machine
//! decides when the DAC resumes. No playback thread is spawned.

use std::io;
use std::sync::atomic::{AtomicBool, Ordering};

use crate::sys::pcm::{AO_DEVICE, DevPcm, PcmAccess, PcmParams, PcmPort};

use super::{AudioError, rate_matches};

/// The DAC is always configured stereo, mirroring the vendor daemon.
const DRIVER_CHANNELS: u32 = 2;
const SAMPLE_BITS: u32 = 16;
const PERIOD_BYTES: u32 = 4096;
const PERIODS: u32 = 12;
const THRESHOLD: u32 = 4096;
/// Below this many sent bytes the vendor state machine reports
/// `DataNotEnough` instead of resuming playback.
const DATA_THRESHOLD: u64 = 4096;
/// Mono input is duplicated in chunks of at most 1024 samples, stereo at
/// most 2048, so one converted chunk never exceeds 4096 output bytes.
const MONO_CHUNK_SAMPLES: usize = 1024;
const STEREO_CHUNK_SAMPLES: usize = 2048;
const MIN_RATE: u32 = 8000;
const MAX_RATE: u32 = 64_000;
const MAX_VOLUME: u8 = 6;
/// `SOURCE_DAC`.
const DAC_SOURCE: i32 = 4;
/// `AKPCM_PLAYDEV_HP`.
const PLAY_DEV_HP: i32 = 1;
/// Muting the DAC clears the signal source.
const SIGNAL_SRC_MUTE: i32 = 0;

static AO_OWNER: AtomicBool = AtomicBool::new(false);

struct AoOwner;

impl AoOwner {
    fn claim() -> Result<Self, AudioError> {
        AO_OWNER
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .map(|_| Self)
            .map_err(|_| AudioError::AoAlreadyOpen)
    }
}

impl Drop for AoOwner {
    fn drop(&mut self) {
        AO_OWNER.store(false, Ordering::Release);
    }
}

/// Playback configuration for [`Ao`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AoConfig {
    /// Playback rate in Hz, 8000..=64000.
    pub sample_rate: u32,
    /// Input channel count, 1 or 2. The DAC is always configured stereo;
    /// mono input is duplicated.
    pub channels: u8,
}

impl AoConfig {
    /// Set both fields; [`Ao::open`] validates the ranges.
    pub fn new(sample_rate: u32, channels: u8) -> Self {
        Self {
            sample_rate,
            channels,
        }
    }
}

/// Driver play status, ported from the vendor `ao_play_status` state
/// machine. The vendor `Reserved` value is never returned.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlayStatus {
    /// Ready to write to the DAC.
    Ready,
    /// Not enough data sent yet to start playback.
    DataNotEnough,
    /// Actively playing.
    Playing,
    /// Playback finished.
    Finished,
}

/// Owns one AO playback device.
pub struct Ao {
    config: AoConfig,
    port: Box<dyn PcmPort>,
    muted: bool,
    routing_incomplete: bool,
    configured: bool,
    data_sent: u64,
    status: PlayStatus,
    // Declared last so the owner releases after the device fd closes.
    owner: Option<AoOwner>,
}

impl Ao {
    /// Open the AO device and claim the process-wide playback owner.
    ///
    /// # Errors
    ///
    /// Returns [`AudioError::AoAlreadyOpen`] while another [`Ao`] is live,
    /// [`AudioError::UnsupportedRate`] or [`AudioError::UnsupportedChannels`]
    /// for an invalid config, or an I/O error when the device cannot be opened.
    pub fn open(config: AoConfig) -> Result<Self, AudioError> {
        validate(&config)?;
        let owner = AoOwner::claim()?;
        let port = DevPcm::open(AO_DEVICE, PcmAccess::Write)?;
        let mut ao = Self::with_port(Box::new(port), config)?;
        ao.owner = Some(owner);
        Ok(ao)
    }

    /// Test seam: validate `config` over an injected port without claiming
    /// the process owner.
    fn with_port(port: Box<dyn PcmPort>, config: AoConfig) -> Result<Self, AudioError> {
        validate(&config)?;
        Ok(Self {
            config,
            port,
            muted: false,
            routing_incomplete: false,
            configured: false,
            data_sent: 0,
            status: PlayStatus::Ready,
            owner: None,
        })
    }

    /// Enable or disable the speaker path.
    ///
    /// # Errors
    ///
    /// Returns an I/O error when the speaker ioctl fails.
    pub fn set_speaker(&mut self, enable: bool) -> Result<(), AudioError> {
        self.port.set_speaker(enable)?;
        Ok(())
    }

    /// Set the driver gain; `0` mutes the DAC source, `1..=6` sets driver
    /// gain `volume - 1`.
    ///
    /// # Errors
    ///
    /// Returns [`AudioError::InvalidOutputVolume`] when `volume > 6`, or an I/O
    /// error when a routing or gain ioctl fails. If the device selection fails
    /// after the source was unmuted, the next write or volume retry routes both
    /// again.
    pub fn set_volume(&mut self, volume: u8) -> Result<(), AudioError> {
        if volume > MAX_VOLUME {
            return Err(AudioError::InvalidOutputVolume(volume));
        }
        if volume == 0 {
            self.port.set_sources(SIGNAL_SRC_MUTE)?;
            self.muted = true;
            self.routing_incomplete = false;
            return Ok(());
        }
        if self.muted {
            self.port.set_sources(DAC_SOURCE)?;
            self.muted = false;
            if let Err(error) = self.port.set_device(PLAY_DEV_HP) {
                self.routing_incomplete = true;
                return Err(AudioError::Io(error));
            }
            self.routing_incomplete = false;
        } else if self.routing_incomplete {
            self.port.set_sources(DAC_SOURCE)?;
            self.port.set_device(PLAY_DEV_HP)?;
            self.routing_incomplete = false;
        }
        self.port.set_gain(i32::from(volume) - 1)?;
        Ok(())
    }

    /// Reset the driver buffers. Play status and sent count are kept.
    ///
    /// # Errors
    ///
    /// Returns an I/O error when the reset ioctl fails.
    pub fn clear_buffer(&mut self) -> Result<(), AudioError> {
        self.port.reset()?;
        Ok(())
    }

    /// Write interleaved 16-bit PCM, converting to stereo and chunking the
    /// driver output to 4096 bytes per write.
    ///
    /// Callers should pass reasonably small chunks (the probe uses 2048 input
    /// bytes per call). A single call larger than the 48 KiB driver ring relies
    /// on the driver draining while bytes are written, because this method only
    /// polls and resumes playback after every byte has been handed over.
    ///
    /// # Errors
    ///
    /// Returns [`AudioError::InvalidPcm`] for an empty or channel-misaligned
    /// buffer, [`AudioError::RateMismatch`] on the first write when the driver
    /// reports a rate more than 2% from the request, and an I/O error when a
    /// device operation fails.
    pub fn write_pcm(&mut self, pcm: &[i16]) -> Result<(), AudioError> {
        let channels = usize::from(self.config.channels);
        if pcm.is_empty() || !pcm.len().is_multiple_of(channels) {
            return Err(AudioError::InvalidPcm);
        }
        self.configure()?;
        let chunk_samples = if self.config.channels == 1 {
            MONO_CHUNK_SAMPLES
        } else {
            STEREO_CHUNK_SAMPLES
        };
        let mut total_out = 0usize;
        let mut start = 0;
        while start < pcm.len() {
            let end = (start + chunk_samples).min(pcm.len());
            let bytes_per_input_sample = if self.config.channels == 1 { 4 } else { 2 };
            let mut chunk = Vec::with_capacity((end - start) * bytes_per_input_sample);
            for &sample in &pcm[start..end] {
                let bytes = sample.to_le_bytes();
                chunk.extend_from_slice(&bytes);
                if self.config.channels == 1 {
                    chunk.extend_from_slice(&bytes);
                }
            }
            let mut written = 0;
            while written < chunk.len() {
                let count = self.port.write(&chunk[written..])?;
                if count == 0 {
                    return Err(AudioError::Io(io::Error::new(
                        io::ErrorKind::WriteZero,
                        "PCM playback device accepted no data",
                    )));
                }
                written += count;
            }
            total_out += written;
            start = end;
        }
        // The vendor polls the driver status before counting the bytes it
        // just handed over; keep that order.
        self.poll_play_status()?;
        self.data_sent += total_out as u64;
        Ok(())
    }

    /// Announce the end of a stream.
    ///
    /// # Errors
    ///
    /// Returns an I/O error when the end-of-stream ioctl fails.
    pub fn notice_frame_end(&mut self) -> Result<(), AudioError> {
        self.port.notice_end()?;
        Ok(())
    }

    /// Poll and return the driver play status.
    ///
    /// # Errors
    ///
    /// Returns an I/O error when the status or resume ioctl fails.
    pub fn play_status(&mut self) -> Result<PlayStatus, AudioError> {
        self.poll_play_status()
    }

    /// Run the vendor play-status state machine once against the driver.
    fn poll_play_status(&mut self) -> Result<PlayStatus, AudioError> {
        let active = self.port.status()? != 0;
        self.status = match (self.status, active) {
            (PlayStatus::Ready, true)
            | (PlayStatus::Finished | PlayStatus::DataNotEnough, true) => {
                self.port.resume(None)?;
                PlayStatus::Playing
            }
            (PlayStatus::Ready, false) if self.data_sent < DATA_THRESHOLD => {
                PlayStatus::DataNotEnough
            }
            (PlayStatus::Playing, false) => PlayStatus::Finished,
            _ => self.status,
        };
        Ok(self.status)
    }

    /// Configure the DAC on the first write: source, device, params, and
    /// rate check. Nothing here resumes playback.
    fn configure(&mut self) -> Result<(), AudioError> {
        if self.configured {
            if !self.muted && self.routing_incomplete {
                self.port.set_sources(DAC_SOURCE)?;
                self.port.set_device(PLAY_DEV_HP)?;
                self.routing_incomplete = false;
            }
            return Ok(());
        }
        if !self.muted {
            self.port.set_sources(DAC_SOURCE)?;
            self.port.set_device(PLAY_DEV_HP)?;
            self.routing_incomplete = false;
        }
        self.port.pause()?;
        let params = PcmParams {
            rate: self.config.sample_rate,
            channels: DRIVER_CHANNELS,
            sample_bits: SAMPLE_BITS,
            period_bytes: PERIOD_BYTES,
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
        self.configured = true;
        Ok(())
    }
}

fn validate(config: &AoConfig) -> Result<(), AudioError> {
    if !(MIN_RATE..=MAX_RATE).contains(&config.sample_rate) {
        return Err(AudioError::UnsupportedRate(config.sample_rate));
    }
    if !(1..=2).contains(&config.channels) {
        return Err(AudioError::UnsupportedChannels(config.channels));
    }
    Ok(())
}

#[cfg(test)]
mod tests;
