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
fn test_aac_rejects_bitrates_the_encoder_would_replace() {
    let with = |sample_rate, channels, bitrate_bps| AacConfig {
        sample_rate,
        channels,
        bitrate_bps,
        header_mode: AacHeaderMode::Raw,
    };
    for (rate, channels, bitrate) in [
        (8_000, 1, 4_000),
        (8_000, 1, 48_000),
        (8_000, 2, 96_000),
        (16_000, 1, 96_000),
        (48_000, 1, 160_000),
        (48_000, 2, 320_000),
    ] {
        let config = with(rate, channels, bitrate);
        config.validate().expect("in range");
    }
    for (rate, channels, bitrate) in [
        (8_000, 1, 3_999),
        (8_000, 2, 7_999),
        (8_000, 1, 48_001),
        (8_000, 1, 64_000),
        (16_000, 1, 128_000),
        (48_000, 1, 160_001),
        (48_000, 2, u32::MAX),
    ] {
        assert!(
            matches!(
                with(rate, channels, bitrate).validate(),
                Err(AacError::InvalidBitrate(value)) if value == bitrate
            ),
            "{rate} Hz, {channels} ch, {bitrate} bps"
        );
    }
}

#[test]
fn test_aac_finish_flushes_last_real_samples() {
    for partial in [0usize, 300, 449, 1023] {
        let config = AacConfig::new(48_000, 1).expect("valid config");
        let mut encoder = AacEncoder::new(config).expect("encoder");
        let total = 1024 * 6 + partial;
        let mut pcm = vec![0i16; total];
        let tone = sine_pcm(48_000, 1, 512);
        pcm[total - 512..].copy_from_slice(&tone);
        let mut frames = encoder.push_pcm(&pcm).expect("push");
        frames.extend(encoder.finish().expect("finish"));

        let asc = rusty_aac::audio_specific_config_bytes(48_000, 1);
        let mut decoder = rusty_aac::AacDecoder::with_config_bytes(&asc).expect("decoder");
        let mut decoded = Vec::new();
        for frame in &frames {
            let audio = decoder
                .decode(&frame.data, Some(frame.pts_samples as i64))
                .expect("decode");
            decoded.extend(audio.samples);
        }

        // The last 256 input samples must come out, delayed by exactly the
        // encoder delay and closer to the input than silence would be.
        let (mut signal, mut noise) = (0f32, 0f32);
        for index in total - 256..total {
            let expected = f32::from(pcm[index]) / 32_768.0;
            let actual = decoded[index + ENCODER_DELAY_SAMPLES];
            signal += expected * expected;
            noise += (expected - actual) * (expected - actual);
        }
        assert!(
            noise < signal / 10.0,
            "partial {partial}: signal {signal}, noise {noise}"
        );
    }
}

#[test]
fn test_aac_survives_sustained_loud_noise() {
    // Divided by zero inside vo-aacenc at the default bitrate before the local
    // guard in adjustPeMinMax; a regression kills the test process.
    let config = AacConfig::new(8_000, 2).expect("valid config");
    let mut encoder = AacEncoder::new(config).expect("encoder");
    let mut state = 7u32;
    let noise: Vec<i16> = (0..1024 * 200 * 2)
        .map(|_| {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (state >> 16) as i16
        })
        .collect();
    assert_eq!(encoder.push_pcm(&noise).expect("push").len(), 200);
}

#[test]
fn test_aac_finish_without_input_is_empty() {
    let config = AacConfig::new(8_000, 1).expect("valid config");
    let mut encoder = AacEncoder::new(config).expect("encoder");
    assert!(encoder.finish().expect("finish").is_empty());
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
    let flushed = encoder.finish().expect("finish");
    assert_eq!(flushed.len(), 2);
    assert_eq!(flushed[0].pts_samples, 4 * 1024);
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
    assert_eq!(tail.len(), 2);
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
    frames.extend(encoder.finish().expect("finish"));
    assert_eq!(frames.len(), 5);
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
    raw_frames.extend(raw_encoder.finish().expect("finish raw"));
    adts_frames.extend(adts_encoder.finish().expect("finish adts"));
    assert_eq!(raw_frames.len(), adts_frames.len());
    assert_eq!(adts_frames.len(), 5);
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

        let asc = rusty_aac::audio_specific_config_bytes(sample_rate, 1);
        let mut decoder = rusty_aac::AacDecoder::with_config_bytes(&asc).expect("decoder");
        let decoded = decoder.decode(&frames[0].data, Some(0)).expect("decode");
        assert_eq!(decoded.sample_rate, sample_rate);
        assert_eq!(decoded.channels, 1);
        assert_eq!(decoded.frames(), 1024);
    }
}
