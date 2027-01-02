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
    #[error("input volume {0} is outside the supported 0..=8 range")]
    InvalidInputVolume(u8),
    #[error("output volume {0} is outside the supported 0..=6 range")]
    InvalidOutputVolume(u8),
    #[error("another audio input is already open")]
    AiAlreadyOpen,
    #[error("another audio output is already open")]
    AoAlreadyOpen,
    #[error("audio capture has not been started")]
    NotRunning,
    #[error("audio hardware runs at {actual} Hz, more than 2% from the requested {requested} Hz")]
    RateMismatch { requested: u32, actual: u32 },
    #[error("timed out waiting for audio capture data")]
    Timeout,
    #[error("PCM buffer is empty or not aligned to the channel count")]
    InvalidPcm,
}

/// Accept no reported rate (unknown) or one within 2% of the request.
///
/// The AK3918 ADC reports `8012` Hz for an `8000` Hz request and `47348` Hz
/// for a `48000` Hz request; the vendor daemon uses the requested rate without
/// resampling. The guard only rejects a gross mismatch.
pub(crate) fn rate_matches(requested: u32, actual: u32) -> bool {
    actual == 0 || actual.abs_diff(requested) <= requested / 50
}

#[cfg(test)]
mod tests {
    use super::rate_matches;

    #[test]
    fn test_rate_matches_allows_two_percent_clock_deviation() {
        assert!(rate_matches(8000, 0));
        assert!(rate_matches(8000, 8012));
        assert!(rate_matches(8000, 8160));
        assert!(rate_matches(8000, 7840));
        assert!(!rate_matches(8000, 8161));
        assert!(!rate_matches(8000, 7839));
        assert!(rate_matches(48000, 47348));
        assert!(rate_matches(48000, 47040));
        assert!(!rate_matches(48000, 47039));
        assert!(!rate_matches(8000, 16000));
    }
}
