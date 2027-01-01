// SPDX-License-Identifier: GPL-3.0-or-later
//! AAC-LC encoding for the Anyka daemon's 16-bit PCM.
//!
//! The encoder is software-only on this SoC. It uses the vendored fixed-point
//! `vo-aacenc` library and emits one 1024-sample AAC frame per full PCM block.

use std::ffi::c_void;

use thiserror::Error;

const FRAME_SAMPLES: u32 = 1024;
const MAX_FRAME_BYTES: usize = 4096;
/// Samples by which decoded output lags the input: one 1024-sample MDCT
/// overlap plus the 576-sample block-switching look-ahead.
const ENCODER_DELAY_SAMPLES: usize = 1600;
const MIN_CHANNEL_BITRATE: u32 = 4_000;
const MAX_CHANNEL_BITRATE: u32 = 160_000;
/// AAC caps a 1024-sample frame at 6144 bits per channel.
const MAX_BITS_PER_SAMPLE: u32 = 6;
const VO_ERR_OUTPUT_BUFFER_SMALL: u32 = 0x8000_0006;

unsafe extern "C" {
    /// Creates a raw-AAC encoder. Returns null on failure and writes the
    /// vo-aacenc status code to `error_out`.
    fn anyka_aac_new(
        sample_rate: u32,
        channels: u32,
        bitrate_bps: u32,
        error_out: *mut u32,
    ) -> *mut c_void;

    /// Encodes exactly one 1024-sample interleaved PCM frame.
    fn anyka_aac_encode(
        encoder: *mut c_void,
        pcm: *const i16,
        samples: usize,
        output: *mut u8,
        output_capacity: usize,
        output_length: *mut u32,
    ) -> u32;

    fn anyka_aac_free(encoder: *mut c_void);
}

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

    /// Reject anything vo-aacenc would not encode as requested. In particular
    /// it silently replaces an out-of-range bitrate with its own, often far
    /// lower, choice instead of failing.
    pub fn validate(&self) -> Result<(), AacError> {
        if default_bitrate(self.sample_rate).is_none() {
            return Err(AacError::UnsupportedSampleRate(self.sample_rate));
        }
        if !(1..=2).contains(&self.channels) {
            return Err(AacError::UnsupportedChannels(self.channels));
        }
        let per_channel = self.bitrate_bps / u32::from(self.channels);
        let max_total = self.sample_rate * MAX_BITS_PER_SAMPLE * u32::from(self.channels);
        if !(MIN_CHANNEL_BITRATE..=MAX_CHANNEL_BITRATE).contains(&per_channel)
            || self.bitrate_bps > max_total
        {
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
    #[error("AAC encoder error: 0x{0:08x}")]
    Codec(u32),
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
    encoder: *mut c_void,
    pending: Vec<i16>,
    frame_index: u64,
    finished: bool,
}

// SAFETY: an `AacEncoder` exclusively owns its vo-aacenc instance. The C
// library keeps mutable state in that instance and only reads static tables;
// moving ownership to another thread does not create aliasing.
unsafe impl Send for AacEncoder {}

impl AacEncoder {
    pub fn new(config: AacConfig) -> Result<Self, AacError> {
        config.validate()?;
        let mut error = 0;
        // SAFETY: `error` is a writable slot. The shim reads only the scalar
        // configuration and returns either a live encoder or null.
        let encoder = unsafe {
            anyka_aac_new(
                config.sample_rate,
                u32::from(config.channels),
                config.bitrate_bps,
                &mut error,
            )
        };
        if encoder.is_null() {
            return Err(AacError::Codec(error));
        }
        let pending = Vec::with_capacity(FRAME_SAMPLES as usize * usize::from(config.channels));
        Ok(Self {
            config,
            encoder,
            pending,
            frame_index: 0,
            finished: false,
        })
    }

    pub fn config(&self) -> &AacConfig {
        &self.config
    }

    /// Push interleaved 16-bit PCM. Every complete 1024-sample block emits a
    /// frame immediately; a partial block is carried to the next call.
    pub fn push_pcm(&mut self, pcm: &[i16]) -> Result<Vec<AacFrame>, AacError> {
        if self.finished {
            return Err(AacError::Finished);
        }
        let channels = usize::from(self.config.channels);
        if !pcm.len().is_multiple_of(channels) {
            return Err(AacError::InvalidPcmLength);
        }
        let frame_len = FRAME_SAMPLES as usize * channels;
        let mut frames = Vec::new();
        let mut rest = pcm;
        while !rest.is_empty() {
            let need = frame_len - self.pending.len();
            let take = need.min(rest.len());
            self.pending.extend_from_slice(&rest[..take]);
            rest = &rest[take..];
            if self.pending.len() == frame_len {
                let mut frame_pcm = std::mem::take(&mut self.pending);
                let encoded = self.encode_pcm(&frame_pcm);
                frame_pcm.clear();
                self.pending = frame_pcm;
                frames.push(encoded?);
            }
        }
        Ok(frames)
    }

    /// Encode buffered trailing samples, then enough silence to push the last
    /// real sample through the encoder delay. Subsequent calls return empty.
    pub fn finish(&mut self) -> Result<Vec<AacFrame>, AacError> {
        if self.finished {
            return Ok(Vec::new());
        }
        self.finished = true;
        if self.pending.is_empty() && self.frame_index == 0 {
            return Ok(Vec::new());
        }
        let channels = usize::from(self.config.channels);
        let frame_len = FRAME_SAMPLES as usize * channels;
        let mut tail = std::mem::take(&mut self.pending);
        let samples = tail.len() / channels + ENCODER_DELAY_SAMPLES;
        tail.resize(samples.div_ceil(FRAME_SAMPLES as usize) * frame_len, 0);
        tail.chunks_exact(frame_len)
            .map(|pcm| self.encode_pcm(pcm))
            .collect()
    }

    fn encode_pcm(&mut self, pcm: &[i16]) -> Result<AacFrame, AacError> {
        let mut raw = vec![0u8; MAX_FRAME_BYTES];
        let mut output_length = 0u32;
        // SAFETY: `encoder` is live for the whole `AacEncoder`; `pcm` and `raw`
        // are valid for the call, and the C shim writes at most `raw.len()`
        // bytes into `raw`.
        let code = unsafe {
            anyka_aac_encode(
                self.encoder,
                pcm.as_ptr(),
                pcm.len(),
                raw.as_mut_ptr(),
                raw.len(),
                &mut output_length,
            )
        };
        if code != 0 {
            return Err(AacError::Codec(code));
        }
        let raw_len = output_length as usize;
        if raw_len > raw.len() {
            return Err(AacError::Codec(VO_ERR_OUTPUT_BUFFER_SMALL));
        }
        raw.truncate(raw_len);
        let data = match self.config.header_mode {
            AacHeaderMode::Raw => raw,
            AacHeaderMode::Adts => {
                let header = self.adts_header(raw_len)?;
                let mut framed = Vec::with_capacity(7 + raw_len);
                framed.extend_from_slice(&header);
                framed.extend_from_slice(&raw);
                framed
            }
        };
        let pts_samples = self.frame_index * u64::from(FRAME_SAMPLES);
        self.frame_index += 1;
        Ok(AacFrame {
            data,
            pts_samples,
            duration_samples: FRAME_SAMPLES,
        })
    }

    fn adts_header(&self, raw_len: usize) -> Result<[u8; 7], AacError> {
        let frame_length = raw_len.checked_add(7).ok_or(AacError::FrameTooLarge)?;
        if frame_length > 0x1fff {
            return Err(AacError::FrameTooLarge);
        }
        let sample_rate_index = match self.config.sample_rate {
            8_000 => 11u8,
            11_025 => 10,
            12_000 => 9,
            16_000 => 8,
            22_050 => 7,
            24_000 => 6,
            32_000 => 5,
            44_100 => 4,
            48_000 => 3,
            other => return Err(AacError::UnsupportedSampleRate(other)),
        };
        let channels = self.config.channels;
        let mut header = [0u8; 7];
        header[0] = 0xFF;
        header[1] = 0xF1;
        header[2] = 0x40 | (sample_rate_index << 2) | ((channels >> 2) & 0x01);
        header[3] = ((channels & 0x03) << 6) | ((frame_length >> 11) & 0x07) as u8;
        header[4] = ((frame_length >> 3) & 0xFF) as u8;
        header[5] = (((frame_length & 0x07) << 5) | 0x1F) as u8;
        header[6] = 0xFC;
        Ok(header)
    }
}

impl Drop for AacEncoder {
    fn drop(&mut self) {
        // SAFETY: `encoder` was returned by `anyka_aac_new` and is freed once here.
        unsafe { anyka_aac_free(self.encoder) };
    }
}

#[cfg(test)]
mod tests;
