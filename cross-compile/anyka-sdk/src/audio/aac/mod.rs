// SPDX-License-Identifier: GPL-3.0-or-later
//! AAC-LC encoding for the Anyka daemon's 16-bit PCM.
//!
//! The encoder is software-only on this SoC. It uses the Apache-2.0
//! `rusty_aac` crate with streaming mode so live input stays bounded.

use thiserror::Error;

use rusty_aac::{
    AacEncoder as RustyAacEncoder, AacEncoderConfig, AdtsHeader, Error as RustyAacError,
};

pub const SUPPORTED_SAMPLE_RATES: [u32; 9] = [
    8_000, 11_025, 12_000, 16_000, 22_050, 24_000, 32_000, 44_100, 48_000,
];

/// Header framing on each encoded frame. The daemon's live path uses `Raw`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AacHeaderMode {
    #[default]
    Raw,
    Adts,
}

/// Vendor default AAC bitrate for a supported sample rate.
pub fn default_bitrate(sample_rate: u32) -> Option<u32> {
    match sample_rate {
        8_000 | 11_025 | 12_000 => Some(16_000),
        16_000 | 22_050 | 24_000 => Some(32_000),
        32_000 => Some(64_000),
        44_100 | 48_000 => Some(128_000),
        _ => None,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AacConfig {
    pub sample_rate: u32,
    pub channels: u8,
    pub bitrate_bps: u32,
    pub header_mode: AacHeaderMode,
}

impl AacConfig {
    /// Build a config with the vendor default bitrate and raw frames.
    pub fn new(sample_rate: u32, channels: u8) -> Result<Self, AacError> {
        let bitrate_bps =
            default_bitrate(sample_rate).ok_or(AacError::UnsupportedSampleRate(sample_rate))?;
        let config = Self {
            sample_rate,
            channels,
            bitrate_bps,
            header_mode: AacHeaderMode::Raw,
        };
        config.validate()?;
        Ok(config)
    }

    pub fn validate(&self) -> Result<(), AacError> {
        if default_bitrate(self.sample_rate).is_none() {
            return Err(AacError::UnsupportedSampleRate(self.sample_rate));
        }
        if !(1..=2).contains(&self.channels) {
            return Err(AacError::UnsupportedChannels(self.channels));
        }
        if self.bitrate_bps == 0 {
            return Err(AacError::InvalidBitrate(self.bitrate_bps));
        }
        Ok(())
    }
}

#[derive(Debug, Error)]
pub enum AacError {
    #[error("unsupported AAC sample rate: {0}")]
    UnsupportedSampleRate(u32),
    #[error("unsupported AAC channel count: {0}")]
    UnsupportedChannels(u8),
    #[error("invalid AAC bitrate: {0}")]
    InvalidBitrate(u32),
    #[error("PCM buffer is not a whole number of interleaved samples")]
    InvalidPcmLength,
    #[error("AAC encoder is already finished")]
    Finished,
    #[error("AAC frame is too large for ADTS framing")]
    FrameTooLarge,
    #[error("AAC encoder error: {0}")]
    Codec(#[from] rusty_aac::Error),
}

/// One encoded AAC access unit, optionally prefixed with a 7-byte ADTS header.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AacFrame {
    pub data: Vec<u8>,
    /// Presentation timestamp in samples (frame index * 1024).
    pub pts_samples: u64,
    pub duration_samples: u32,
}

pub struct AacEncoder {
    config: AacConfig,
    inner: rusty_aac::AacEncoder,
    finished: bool,
}

impl AacEncoder {
    pub fn new(config: AacConfig) -> Result<Self, AacError> {
        config.validate()?;
        let mut inner = RustyAacEncoder::new(AacEncoderConfig {
            bitrate_bps: config.bitrate_bps,
            ..AacEncoderConfig::default()
        });
        inner.set_streaming(true);
        Ok(Self {
            config,
            inner,
            finished: false,
        })
    }

    pub fn config(&self) -> &AacConfig {
        &self.config
    }

    /// Push interleaved 16-bit PCM. Returns every frame that became ready.
    pub fn push_pcm(&mut self, pcm: &[i16]) -> Result<Vec<AacFrame>, AacError> {
        if self.finished {
            return Err(AacError::Finished);
        }
        if !pcm.len().is_multiple_of(usize::from(self.config.channels)) {
            return Err(AacError::InvalidPcmLength);
        }
        let mut interleaved = Vec::with_capacity(pcm.len());
        interleaved.extend(pcm.iter().map(|sample| f32::from(*sample) / 32768.0));
        self.inner.push_pcm(
            &interleaved,
            u16::from(self.config.channels),
            self.config.sample_rate,
        )?;
        self.drain()
    }

    /// Drain delayed frames after the stream ends. Subsequent calls return empty.
    pub fn finish(&mut self) -> Result<Vec<AacFrame>, AacError> {
        if !self.finished {
            self.inner.finish();
            self.finished = true;
        }
        self.drain()
    }

    fn drain(&mut self) -> Result<Vec<AacFrame>, AacError> {
        let mut frames = Vec::new();
        loop {
            match self.inner.next_packet() {
                Ok(packet) => frames.push(self.wrap_packet(packet)?),
                Err(RustyAacError::Again) | Err(RustyAacError::Eof) => break,
                Err(error) => return Err(AacError::Codec(error)),
            }
        }
        Ok(frames)
    }

    fn wrap_packet(&self, packet: rusty_aac::EncodedPacket) -> Result<AacFrame, AacError> {
        let data = match self.config.header_mode {
            AacHeaderMode::Raw => packet.data,
            AacHeaderMode::Adts => {
                let frame_length = 7usize
                    .checked_add(packet.data.len())
                    .ok_or(AacError::FrameTooLarge)?;
                if frame_length > 0x1fff {
                    return Err(AacError::FrameTooLarge);
                }
                let header = rusty_aac::write_adts_header(&AdtsHeader {
                    object_type: 2,
                    sample_rate: self.config.sample_rate,
                    channels: u16::from(self.config.channels),
                    frame_length,
                    header_len: 7,
                });
                let mut framed = Vec::with_capacity(frame_length);
                framed.extend_from_slice(&header);
                framed.extend_from_slice(&packet.data);
                framed
            }
        };
        Ok(AacFrame {
            data,
            pts_samples: packet.pts.max(0) as u64,
            duration_samples: packet.duration,
        })
    }
}

#[cfg(test)]
mod tests;
