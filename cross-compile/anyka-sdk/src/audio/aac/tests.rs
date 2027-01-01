use super::*;

#[test]
fn test_aac_encoder_is_send() {
    fn assert_send<T: Send>() {}
    assert_send::<AacEncoder>();
}

fn sine_pcm(sample_rate: u32, channels: u8, frames: usize) -> Vec<i16> {
    let mut out = Vec::with_capacity(frames * channels as usize);
    for index in 0..frames {
        let phase = 2.0 * std::f32::consts::PI * 440.0 * index as f32 / sample_rate as f32;
        let sample = (phase.sin() * 0.25 * 32767.0) as i16;
        for _ in 0..channels {
            out.push(sample);
        }
    }
    out
}

#[test]
fn test_aac_default_bitrates_match_vendor() {
    assert_eq!(default_bitrate(8_000), Some(16_000));
    assert_eq!(default_bitrate(11_025), Some(16_000));
    assert_eq!(default_bitrate(12_000), Some(16_000));
    assert_eq!(default_bitrate(16_000), Some(32_000));
    assert_eq!(default_bitrate(22_050), Some(32_000));
    assert_eq!(default_bitrate(24_000), Some(32_000));
    assert_eq!(default_bitrate(32_000), Some(64_000));
    assert_eq!(default_bitrate(44_100), Some(128_000));
    assert_eq!(default_bitrate(48_000), Some(128_000));
    assert_eq!(default_bitrate(7_350), None);
    assert_eq!(default_bitrate(64_000), None);
    assert_eq!(default_bitrate(96_000), None);
    assert_eq!(default_bitrate(12_345), None);
}

#[test]
fn test_aac_config_validation_matches_vendor_limits() {
    let config = AacConfig::new(8_000, 1).expect("valid config");
    assert_eq!(config.sample_rate, 8_000);
    assert_eq!(config.channels, 1);
    assert_eq!(config.bitrate_bps, 16_000);
    assert_eq!(config.header_mode, AacHeaderMode::Raw);
    config.validate().expect("valid config");
    assert!(matches!(
        AacConfig::new(7_350, 1),
        Err(AacError::UnsupportedSampleRate(7_350))
    ));
    assert!(matches!(
        AacConfig::new(64_000, 1),
        Err(AacError::UnsupportedSampleRate(64_000))
    ));
    assert!(matches!(
        AacConfig::new(8_000, 0),
        Err(AacError::UnsupportedChannels(0))
    ));
    assert!(matches!(
        AacConfig::new(8_000, 3),
        Err(AacError::UnsupportedChannels(3))
    ));
    let bad_bitrate = AacConfig {
        bitrate_bps: 0,
        ..config
    };
    assert!(matches!(
        bad_bitrate.validate(),
        Err(AacError::InvalidBitrate(0))
    ));
    assert!(matches!(
        AacEncoder::new(bad_bitrate),
        Err(AacError::InvalidBitrate(0))
    ));
}

#[test]
fn test_aac_synchronous_cadence_and_pts() {
    let config = AacConfig::new(8_000, 1).expect("valid config");
    let mut encoder = AacEncoder::new(config).expect("encoder");
    assert_eq!(encoder.config(), &config);
    let tone = sine_pcm(8_000, 1, 1024 * 4);
    let mut emitted = Vec::new();
    for block in 0..4 {
        let chunk = &tone[block * 1024..(block + 1) * 1024];
        let frames = encoder.push_pcm(chunk).expect("push");
        assert_eq!(frames.len(), 1);
        assert_eq!(frames[0].pts_samples, block as u64 * 1024);
        assert_eq!(frames[0].duration_samples, 1024);
        assert!(!frames[0].data.is_empty());
        emitted.extend(frames);
    }
    assert_eq!(emitted.len(), 4);
    assert!(encoder.finish().expect("finish").is_empty());
    assert!(
        emitted
            .iter()
            .all(|frame| frame.duration_samples == 1024 && !frame.data.is_empty())
    );
    assert!(matches!(
        encoder.push_pcm(&tone[..1024]),
        Err(AacError::Finished)
    ));
    assert!(encoder.finish().expect("second finish").is_empty());
}

#[test]
fn test_aac_carries_partial_blocks_across_pushes() {
    let config = AacConfig::new(8_000, 1).expect("valid config");
    let mut encoder = AacEncoder::new(config).expect("encoder");
    let tone = sine_pcm(8_000, 1, 1024 * 2);

    assert!(encoder.push_pcm(&tone[..500]).expect("first").is_empty());
    let second = encoder.push_pcm(&tone[500..1524]).expect("second");
    assert_eq!(second.len(), 1);
    assert_eq!(second[0].pts_samples, 0);
    let third = encoder.push_pcm(&tone[1524..]).expect("third");
    assert_eq!(third.len(), 1);
    assert_eq!(third[0].pts_samples, 1024);
    assert!(encoder.finish().expect("finish").is_empty());
}

#[test]
fn test_aac_finish_pads_partial_frame() {
    let config = AacConfig::new(8_000, 1).expect("valid config");
    let mut encoder = AacEncoder::new(config).expect("encoder");
    let tone = sine_pcm(8_000, 1, 1024 * 2 + 300);

    let mut frames = encoder.push_pcm(&tone).expect("push");
    assert_eq!(frames.len(), 2);
    assert_eq!(frames[0].pts_samples, 0);
    assert_eq!(frames[1].pts_samples, 1024);

    let tail = encoder.finish().expect("finish");
    assert_eq!(tail.len(), 1);
    assert_eq!(tail[0].pts_samples, 2048);
    assert_eq!(tail[0].duration_samples, 1024);
    frames.extend(tail);

    let asc = rusty_aac::audio_specific_config_bytes(8_000, 1);
    let mut decoder = rusty_aac::AacDecoder::with_config_bytes(&asc).expect("decoder");
    for frame in &frames {
        let decoded = decoder
            .decode(&frame.data, Some(frame.pts_samples as i64))
            .expect("decode");
        assert_eq!(decoded.sample_rate, 8_000);
        assert_eq!(decoded.channels, 1);
        assert_eq!(decoded.frames(), 1024);
    }
    assert!(encoder.finish().expect("second finish").is_empty());
}

#[test]
fn test_aac_raw_frames_decode_at_8khz_mono() {
    let config = AacConfig::new(8_000, 1).expect("valid config");
    let mut encoder = AacEncoder::new(config).expect("encoder");
    let tone = sine_pcm(8_000, 1, 1024 * 3);
    let mut frames = Vec::new();
    for block in 0..3 {
        let block_frames = encoder
            .push_pcm(&tone[block * 1024..(block + 1) * 1024])
            .expect("push");
        assert_eq!(block_frames.len(), 1);
        frames.extend(block_frames);
    }
    assert!(encoder.finish().expect("finish").is_empty());
    assert_eq!(frames.len(), 3);
    let asc = rusty_aac::audio_specific_config_bytes(8_000, 1);
    let mut decoder = rusty_aac::AacDecoder::with_config_bytes(&asc).expect("decoder");
    for frame in &frames {
        let decoded = decoder
            .decode(&frame.data, Some(frame.pts_samples as i64))
            .expect("decode");
        assert_eq!(decoded.sample_rate, 8_000);
        assert_eq!(decoded.channels, 1);
        assert_eq!(decoded.frames(), 1024);
        assert_eq!(decoded.pts, Some(frame.pts_samples as i64));
    }
}

#[test]
fn test_aac_adts_frames_match_raw_mode_and_decode() {
    let raw_config = AacConfig::new(48_000, 2).expect("valid config");
    let adts_config = AacConfig {
        header_mode: AacHeaderMode::Adts,
        ..raw_config
    };
    let mut raw_encoder = AacEncoder::new(raw_config).expect("raw encoder");
    let mut adts_encoder = AacEncoder::new(adts_config).expect("adts encoder");
    let tone = sine_pcm(48_000, 2, 1024 * 3);
    let mut raw_frames = Vec::new();
    let mut adts_frames = Vec::new();
    for block in 0..3 {
        let chunk = &tone[block * 1024 * 2..(block + 1) * 1024 * 2];
        let raw_block = raw_encoder.push_pcm(chunk).expect("push raw");
        let adts_block = adts_encoder.push_pcm(chunk).expect("push adts");
        assert_eq!(raw_block.len(), 1);
        assert_eq!(adts_block.len(), 1);
        raw_frames.extend(raw_block);
        adts_frames.extend(adts_block);
    }
    assert!(raw_encoder.finish().expect("finish raw").is_empty());
    assert!(adts_encoder.finish().expect("finish adts").is_empty());
    assert_eq!(raw_frames.len(), adts_frames.len());
    assert_eq!(adts_frames.len(), 3);
    let mut decoder = rusty_aac::AacDecoder::new();
    for (raw, adts) in raw_frames.iter().zip(adts_frames.iter()) {
        assert_eq!(&adts.data[7..], raw.data.as_slice());
        let header = rusty_aac::parse_adts(&adts.data).expect("ADTS header");
        assert_eq!(header.object_type, 2);
        assert_eq!(
            header.sample_rate,
            48_000,
            "header: {:02x?}",
            &adts.data[..7]
        );
        assert_eq!(header.channels, 2);
        assert_eq!(header.header_len, 7);
        assert_eq!(header.frame_length, adts.data.len());
        assert_eq!(adts.pts_samples, raw.pts_samples);
        let decoded = decoder
            .decode(&adts.data, Some(adts.pts_samples as i64))
            .expect("decode ADTS");
        assert_eq!(decoded.sample_rate, 48_000);
        assert_eq!(decoded.channels, 2);
        assert_eq!(decoded.frames(), 1024);
    }
}

#[test]
fn test_aac_rejects_partial_interleaved_stereo_sample() {
    let config = AacConfig::new(48_000, 2).expect("valid config");
    let mut encoder = AacEncoder::new(config).expect("encoder");
    assert!(matches!(
        encoder.push_pcm(&[0i16; 3]),
        Err(AacError::InvalidPcmLength)
    ));
    let tone = sine_pcm(48_000, 2, 1024);
    let frames = encoder.push_pcm(&tone).expect("push after error");
    assert_eq!(frames.len(), 1);
    assert_eq!(frames[0].pts_samples, 0);
}

#[test]
fn test_aac_encodes_all_supported_sample_rates() {
    for sample_rate in SUPPORTED_SAMPLE_RATES {
        let config = AacConfig::new(sample_rate, 1).expect("valid config");
        let mut encoder = AacEncoder::new(config).expect("encoder");
        let tone = sine_pcm(sample_rate, 1, 1024);
        let frames = encoder.push_pcm(&tone).expect("push");
        assert_eq!(frames.len(), 1, "rate {sample_rate}");
        assert!(!frames[0].data.is_empty(), "rate {sample_rate}");
        assert!(encoder.finish().expect("finish").is_empty());

        let asc = rusty_aac::audio_specific_config_bytes(sample_rate, 1);
        let mut decoder = rusty_aac::AacDecoder::with_config_bytes(&asc).expect("decoder");
        let decoded = decoder.decode(&frames[0].data, Some(0)).expect("decode");
        assert_eq!(decoded.sample_rate, sample_rate);
        assert_eq!(decoded.channels, 1);
        assert_eq!(decoded.frames(), 1024);
    }
}
