// SPDX-License-Identifier: GPL-3.0-or-later
//! Audio capture, playback, and AAC encoding.

pub mod aac;
pub mod ai;
pub mod ao;

pub use ai::{Ai, AiConfig, InputSource, PcmFrame};
pub use ao::{Ao, AoConfig, PlayStatus};

/// Errors shared by the PCM capture and playback paths.
#[derive(Debug, thiserror::Error)]
pub enum AudioError {
    #[error("audio I/O failed: {0}")]
    Io(#[from] std::io::Error),
    #[error("sample rate {0} Hz is outside the supported 8000..=64000 Hz range")]
    UnsupportedRate(u32),
    #[error("channel count {0} is outside the supported 1..=2 range")]
    UnsupportedChannels(u8),
    #[error("frame interval {0} ms is outside the supported 10..=200 ms range")]
    InvalidFrameInterval(u16),
    #[error("volume {0} is outside the supported range")]
    InvalidVolume(u8),
    #[error("another audio input is already open")]
    AiAlreadyOpen,
    #[error("another audio output is already open")]
    AoAlreadyOpen,
    #[error("audio capture has not been started")]
    NotRunning,
    #[error("audio hardware runs at {actual} Hz, not the requested {requested} Hz")]
    RateMismatch { requested: u32, actual: u32 },
    #[error("timed out waiting for audio capture data")]
    Timeout,
    #[error("PCM buffer is empty or not aligned to the channel count")]
    InvalidPcm,
}
