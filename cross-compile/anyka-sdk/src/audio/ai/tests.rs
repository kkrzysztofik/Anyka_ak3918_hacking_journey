use std::sync::{Arc, Mutex};

use super::super::AudioError;
use super::*;
use crate::sys::pcm::{PcmFeatures, PcmParams, PcmPort};

fn assert_send<T: Send>() {}

/// Scripted PCM port state shared between the fake and the test.
#[derive(Default)]
struct FakeState {
    log: Vec<String>,
    features: PcmFeatures,
    data: Vec<u8>,
    read_chunk: usize,
    timers: Vec<u64>,
    fail_device_once: bool,
    fail_read_after: Option<usize>,
}

/// Lock helper tolerant of poisoned state in tests.
fn lock(state: &Arc<Mutex<FakeState>>) -> std::sync::MutexGuard<'_, FakeState> {
    state
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

impl FakeState {
    fn new() -> Self {
        Self {
            log: Vec::new(),
            features: PcmFeatures::default(),
            data: Vec::new(),
            read_chunk: usize::MAX,
            timers: Vec::new(),
            fail_device_once: false,
            fail_read_after: None,
        }
    }
}

/// Fake [`PcmPort`] that records calls and serves canned data.
struct FakePort {
    state: Arc<Mutex<FakeState>>,
}

impl FakePort {
    fn new() -> Self {
        Self {
            state: Arc::new(Mutex::new(FakeState::new())),
        }
    }
}

impl PcmPort for FakePort {
    fn pause(&mut self) -> io::Result<()> {
        lock(&self.state).log.push("pause".into());
        Ok(())
    }

    fn prepare(&mut self) -> io::Result<()> {
        lock(&self.state).log.push("prepare".into());
        Ok(())
    }

    fn reset(&mut self) -> io::Result<()> {
        lock(&self.state).log.push("reset".into());
        Ok(())
    }

    fn notice_end(&mut self) -> io::Result<()> {
        lock(&self.state).log.push("notice_end".into());
        Ok(())
    }

    fn resume(&mut self, flags: Option<i32>) -> io::Result<()> {
        let entry = match flags {
            Some(flags) => format!("resume:{flags}"),
            None => "resume:null".to_string(),
        };
        lock(&self.state).log.push(entry);
        Ok(())
    }

    fn set_params(&mut self, params: &PcmParams) -> io::Result<()> {
        let entry = format!(
            "set_params:{}/{}/{}/{}/{}/{}/{}",
            params.rate,
            params.channels,
            params.sample_bits,
            params.period_bytes,
            params.periods,
            params.threshold,
            params.reserved,
        );
        lock(&self.state).log.push(entry);
        Ok(())
    }

    fn get_features(&mut self) -> io::Result<PcmFeatures> {
        lock(&self.state).log.push("get_features".into());
        Ok(lock(&self.state).features)
    }

    fn set_sources(&mut self, source: i32) -> io::Result<()> {
        lock(&self.state).log.push(format!("set_sources:{source}"));
        Ok(())
    }

    fn set_gain(&mut self, gain: i32) -> io::Result<()> {
        lock(&self.state).log.push(format!("set_gain:{gain}"));
        Ok(())
    }

    fn set_device(&mut self, device: i32) -> io::Result<()> {
        let mut state = lock(&self.state);
        if state.fail_device_once {
            state.fail_device_once = false;
            state.log.push(format!("set_device:{device}:fail"));
            return Err(io::Error::other("device failed"));
        }
        state.log.push(format!("set_device:{device}"));
        Ok(())
    }

    fn set_speaker(&mut self, enable: bool) -> io::Result<()> {
        lock(&self.state)
            .log
            .push(format!("set_speaker:{}", u8::from(enable)));
        Ok(())
    }

    fn data_length(&mut self) -> io::Result<u64> {
        lock(&self.state).log.push("data_length".into());
        Ok(lock(&self.state).data.len() as u64)
    }

    fn timer(&mut self) -> io::Result<u64> {
        lock(&self.state).log.push("timer".into());
        let mut state = lock(&self.state);
        if state.timers.is_empty() {
            Ok(0)
        } else {
            Ok(state.timers.remove(0))
        }
    }

    fn status(&mut self) -> io::Result<i32> {
        lock(&self.state).log.push("status".into());
        Ok(0)
    }

    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let mut state = lock(&self.state);
        if let Some(0) = state.fail_read_after {
            state.fail_read_after = None;
            state.log.push("read:error".into());
            return Err(io::Error::other("read failed"));
        }
        if let Some(remaining) = state.fail_read_after {
            state.fail_read_after = Some(remaining - 1);
        }
        let take = buf.len().min(state.read_chunk).min(state.data.len());
        let out = state.data.drain(..take).collect::<Vec<u8>>();
        state.log.push(format!("read:{take}"));
        buf[..take].copy_from_slice(&out);
        Ok(take)
    }

    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        lock(&self.state).log.push(format!("write:{}", buf.len()));
        Ok(buf.len())
    }
}

fn config(rate: u32, channels: u8, interval_ms: u16) -> AiConfig {
    AiConfig {
        sample_rate: rate,
        channels,
        frame_interval_ms: interval_ms,
        source: InputSource::Mic,
    }
}

fn mono_samples(samples: std::ops::Range<i16>) -> Vec<u8> {
    samples.flat_map(|sample| sample.to_le_bytes()).collect()
}

fn ai_with(state: &Arc<Mutex<FakeState>>, config: AiConfig) -> Ai {
    Ai::with_port(
        Box::new(FakePort {
            state: Arc::clone(state),
        }),
        config,
    )
    .expect("valid config")
}

#[test]
fn test_ai_config_rejects_invalid_values() {
    for rate in [7999, 64_001] {
        assert!(matches!(
            Ai::with_port(Box::new(FakePort::new()), config(rate, 1, 100)),
            Err(AudioError::UnsupportedRate(rejected)) if rejected == rate
        ));
    }
    for channels in [0, 3] {
        assert!(matches!(
            Ai::with_port(Box::new(FakePort::new()), config(8000, channels, 100)),
            Err(AudioError::UnsupportedChannels(rejected)) if rejected == channels
        ));
    }
    for interval in [9, 201] {
        assert!(matches!(
            Ai::with_port(Box::new(FakePort::new()), config(8000, 1, interval)),
            Err(AudioError::InvalidFrameInterval(rejected)) if rejected == interval
        ));
    }
    assert!(Ai::with_port(Box::new(FakePort::new()), config(8000, 1, 10)).is_ok());
    assert!(Ai::with_port(Box::new(FakePort::new()), config(64_000, 2, 200)).is_ok());
}

#[test]
fn test_ai_frame_bytes_matches_vendor_formula() {
    assert_eq!(frame_bytes(&config(8000, 1, 100)), 1600);
    assert_eq!(frame_bytes(&config(8000, 1, 128)), 2048);
    assert_eq!(frame_bytes(&config(16_000, 1, 64)), 2048);
    assert_eq!(frame_bytes(&config(48_000, 1, 21)), 2016);
    // 11025 Hz * 100 ms * 2 / 1000 = 2205 bytes; odd counts round up.
    assert_eq!(frame_bytes(&config(11_025, 1, 100)), 2206);
}

#[test]
fn test_ai_owner_is_exclusive() {
    let first = AiOwner::claim().expect("first claim");
    assert!(matches!(AiOwner::claim(), Err(AudioError::AiAlreadyOpen)));
    drop(first);
    assert!(AiOwner::claim().is_ok());
}

#[test]
fn test_ai_start_applies_source_and_disables_filters() {
    let state = Arc::new(Mutex::new(FakeState::new()));
    lock(&state).features.actual_rate = 8000;
    let mut ai = ai_with(&state, config(8000, 1, 100));
    ai.start().expect("start");
    assert_eq!(
        lock(&state).log,
        vec![
            "set_sources:2",
            "set_device:1",
            "pause",
            "set_params:8000/1/16/2048/16/2048/0",
            "prepare",
            "get_features",
            "pause",
            "resume:0",
        ]
    );
}

#[test]
fn test_ai_start_rejects_rate_mismatch() {
    let state = Arc::new(Mutex::new(FakeState::new()));
    lock(&state).features.actual_rate = 16_000;
    let mut ai = ai_with(&state, config(8000, 1, 100));
    assert!(matches!(
        ai.start(),
        Err(AudioError::RateMismatch {
            requested: 8000,
            actual: 16_000,
        })
    ));
    assert!(matches!(
        ai.read_frame(Some(Duration::ZERO)),
        Err(AudioError::NotRunning)
    ));
}

#[test]
fn test_ai_start_accepts_clock_deviation() {
    let state = Arc::new(Mutex::new(FakeState::new()));
    lock(&state).features.actual_rate = 8012;
    let mut ai = ai_with(&state, config(8000, 1, 100));
    ai.start().expect("start with 12 Hz clock offset");
    assert!(matches!(
        ai.read_frame(Some(Duration::ZERO)),
        Err(AudioError::Timeout)
    ));
}

#[test]
fn test_ai_read_frame_requires_start() {
    let state = Arc::new(Mutex::new(FakeState::new()));
    let mut ai = ai_with(&state, config(8000, 1, 100));
    assert!(matches!(
        ai.read_frame(Some(Duration::ZERO)),
        Err(AudioError::NotRunning)
    ));
}

#[test]
fn test_ai_read_frame_chunks_periods_and_carries_partial_frames() {
    let state = Arc::new(Mutex::new(FakeState::new()));
    lock(&state).features.actual_rate = 8000;
    lock(&state).data = mono_samples(0..2048);
    lock(&state).timers = vec![10_000, 10_100];
    let mut ai = ai_with(&state, config(8000, 1, 100));
    ai.start().expect("start");
    // Two 2048-byte periods carry 1600-byte frames with 448/896 bytes left.
    let first = ai
        .read_frame(Some(Duration::from_millis(50)))
        .expect("first frame");
    assert_eq!(first.data, (0..800).collect::<Vec<i16>>());
    let second = ai
        .read_frame(Some(Duration::from_millis(50)))
        .expect("second frame");
    assert_eq!(second.data, (800..1600).collect::<Vec<i16>>());
}

#[test]
fn test_ai_read_frame_duplicates_mono_for_stereo() {
    let state = Arc::new(Mutex::new(FakeState::new()));
    lock(&state).features.actual_rate = 8000;
    lock(&state).data = mono_samples(0..1024);
    lock(&state).timers = vec![10_000];
    let mut ai = ai_with(&state, config(8000, 2, 100));
    ai.start().expect("start");
    let frame = ai
        .read_frame(Some(Duration::from_millis(50)))
        .expect("frame");
    // Mono input duplicated sample-by-sample; 1600 bytes is 800 mono samples.
    assert_eq!(
        frame.data,
        (0..800i16)
            .flat_map(|sample| [sample, sample])
            .collect::<Vec<i16>>()
    );
    // Timer math still uses mono bytes: 448 pending bytes at 8 kHz is 28 ms.
    assert_eq!(frame.timestamp_ms, 9972);
}

#[test]
fn test_ai_read_frame_retries_partial_reads() {
    let state = Arc::new(Mutex::new(FakeState::new()));
    lock(&state).features.actual_rate = 8000;
    lock(&state).data = mono_samples(0..1024);
    lock(&state).read_chunk = 500;
    let mut ai = ai_with(&state, config(8000, 1, 100));
    ai.start().expect("start");
    let frame = ai
        .read_frame(Some(Duration::from_millis(50)))
        .expect("frame");
    assert_eq!(frame.data, (0..800).collect::<Vec<i16>>());
    let reads: Vec<String> = lock(&state)
        .log
        .iter()
        .filter(|entry| entry.starts_with("read:"))
        .cloned()
        .collect();
    assert_eq!(
        reads,
        ["read:500", "read:500", "read:500", "read:500", "read:48"]
    );
    // 500+500+500+500+48 reassembles one full 2048-byte period.
}

#[test]
fn test_ai_read_frame_timeout_preserves_pending() {
    let state = Arc::new(Mutex::new(FakeState::new()));
    lock(&state).features.actual_rate = 64_000;
    // 64 kHz / 200 ms frames are 25_600 bytes, more than one 2048-byte period.
    let mut ai = ai_with(&state, config(64_000, 1, 200));
    ai.start().expect("start");
    lock(&state).data = mono_samples(0..1024);
    let timed_out = ai.read_frame(Some(Duration::from_millis(5)));
    assert!(matches!(timed_out, Err(AudioError::Timeout)));
    lock(&state).data = mono_samples(1024..13_312);
    lock(&state).timers = vec![20_000];
    let frame = ai
        .read_frame(Some(Duration::from_millis(50)))
        .expect("frame after retained period");
    assert_eq!(frame.data.len(), 12_800);
    assert_eq!(&frame.data[..3], &[0, 1, 2]);
    assert_eq!(&frame.data[12_797..], &[12_797, 12_798, 12_799]);
    // remaining_after is 1024 bytes = 8 ms at 64 kHz.
    assert_eq!(frame.timestamp_ms, 19_992);
}

#[test]
fn test_ai_timestamp_uses_remaining_bytes_and_drift_correction() {
    let state = Arc::new(Mutex::new(FakeState::new()));
    lock(&state).features.actual_rate = 8000;
    lock(&state).data = mono_samples(0..3072);
    lock(&state).timers = vec![10_000, 10_133, 10_271];
    let mut ai = ai_with(&state, config(8000, 1, 100));
    ai.start().expect("start");
    // First frame: timer 10000 minus the 448 remaining bytes (28 ms).
    let first = ai
        .read_frame(Some(Duration::from_millis(50)))
        .expect("first frame");
    assert_eq!(first.timestamp_ms, 9972);
    // Second frame: a 5 ms deviation snaps to previous + interval.
    let second = ai
        .read_frame(Some(Duration::from_millis(50)))
        .expect("second frame");
    assert_eq!(second.timestamp_ms, 10_072);
    // Third frame: a 15 ms deviation uses the computed value.
    let third = ai
        .read_frame(Some(Duration::from_millis(50)))
        .expect("third frame");
    assert_eq!(third.timestamp_ms, 10_187);
}

#[test]
fn test_ai_set_source_handles_mute_and_change() {
    let state = Arc::new(Mutex::new(FakeState::new()));
    let mut ai = ai_with(&state, config(8000, 1, 100));
    ai.set_source(InputSource::Mic).expect("mic");
    assert_eq!(lock(&state).log, vec!["set_sources:2", "set_device:1"]);
    ai.set_source(InputSource::Mic).expect("mic again");
    assert_eq!(lock(&state).log.len(), 2);
    ai.set_source(InputSource::LineIn).expect("line in");
    assert_eq!(
        &lock(&state).log[2..],
        ["set_sources:4", "set_device:2"].map(String::from)
    );
    ai.set_volume(0).expect("mute");
    assert_eq!(
        lock(&state).log.last().map(String::as_str),
        Some("set_sources:0")
    );
    let muted_len = lock(&state).log.len();
    ai.set_source(InputSource::Mic)
        .expect("muted source change");
    assert_eq!(lock(&state).log.len(), muted_len);
    ai.set_volume(8).expect("unmute");
    // The muted `set_source(Mic)` stored Mic as the desired source, so the
    // unmute restores Mic before applying gain 7.
    assert_eq!(
        &lock(&state).log[muted_len..],
        ["set_sources:2", "set_device:1", "set_gain:7"].map(String::from)
    );
}

#[test]
fn test_ai_set_volume_validates_and_restores_source() {
    let state = Arc::new(Mutex::new(FakeState::new()));
    let mut ai = ai_with(&state, config(8000, 1, 100));
    assert!(matches!(
        ai.set_volume(9),
        Err(AudioError::InvalidInputVolume(9))
    ));
    assert!(lock(&state).log.is_empty());
    ai.set_volume(0).expect("mute");
    assert_eq!(lock(&state).log, vec!["set_sources:0"]);
    ai.set_volume(8).expect("unmute");
    assert_eq!(
        &lock(&state).log[1..],
        ["set_sources:2", "set_device:1", "set_gain:7"].map(String::from)
    );
}

#[test]
fn test_ai_clear_buffer_discards_queued_frames() {
    let state = Arc::new(Mutex::new(FakeState::new()));
    lock(&state).features.actual_rate = 8000;
    lock(&state).data = mono_samples(0..1024);
    lock(&state).timers = vec![0, 0];
    // 8 kHz / 64 ms frames are 1024 bytes, so one period yields two frames.
    let mut ai = ai_with(&state, config(8000, 1, 64));
    ai.start().expect("start");
    let first = ai
        .read_frame(Some(Duration::from_millis(50)))
        .expect("first frame");
    assert_eq!(first.data.len(), 512);
    ai.clear_buffer().expect("clear");
    assert!(lock(&state).log.contains(&"reset".to_string()));
    // The stale queued frame is gone; a non-blocking read times out instead.
    assert!(matches!(
        ai.read_frame(Some(Duration::ZERO)),
        Err(AudioError::Timeout)
    ));
}

#[test]
fn test_ai_stop_and_restart() {
    let state = Arc::new(Mutex::new(FakeState::new()));
    lock(&state).features.actual_rate = 8000;
    lock(&state).data = mono_samples(0..1024);
    lock(&state).timers = vec![5_000];
    let mut ai = ai_with(&state, config(8000, 1, 100));
    ai.start().expect("start");
    let first = ai
        .read_frame(Some(Duration::from_millis(50)))
        .expect("frame");
    assert_eq!(first.data, (0..800).collect::<Vec<i16>>());
    ai.stop().expect("stop");
    assert!(matches!(
        ai.read_frame(Some(Duration::ZERO)),
        Err(AudioError::NotRunning)
    ));
    let pauses = lock(&state).log.iter().filter(|e| *e == "pause").count();
    ai.stop().expect("second stop is a no-op");
    assert_eq!(
        lock(&state).log.iter().filter(|e| *e == "pause").count(),
        pauses,
    );
    lock(&state).data = mono_samples(1024..2048);
    lock(&state).timers.push(6_000);
    ai.start().expect("restart");
    let second = ai
        .read_frame(Some(Duration::from_millis(50)))
        .expect("frame after restart");
    assert_eq!(second.data, (1024..1824).collect::<Vec<i16>>());
    assert_eq!(second.timestamp_ms, 5972);
}

#[test]
fn test_ai_zero_read_reports_unexpected_eof() {
    let state = Arc::new(Mutex::new(FakeState::new()));
    lock(&state).features.actual_rate = 8_000;
    lock(&state).data = mono_samples(0..2048);
    lock(&state).read_chunk = 0;
    let mut ai = ai_with(&state, config(8000, 1, 100));
    ai.start().expect("start");
    match ai.read_frame(Some(Duration::ZERO)) {
        Err(AudioError::Io(error)) => {
            assert_eq!(error.kind(), std::io::ErrorKind::UnexpectedEof);
        }
        other => panic!("expected UnexpectedEof, got {other:?}"),
    }
}

#[test]
fn test_ai_unmute_device_failure_retries_routing() {
    let state = Arc::new(Mutex::new(FakeState::new()));
    let mut ai = ai_with(&state, config(8000, 1, 100));
    ai.set_volume(0).expect("mute");
    lock(&state).fail_device_once = true;
    assert!(matches!(ai.set_volume(1), Err(AudioError::Io(_))));
    lock(&state).log.clear();
    ai.set_volume(1).expect("retry");
    assert_eq!(
        &lock(&state).log[..],
        ["set_sources:2", "set_device:1", "set_gain:0"].map(String::from)
    );
}

#[test]
fn test_ai_set_source_device_failure_restores_previous_source() {
    let state = Arc::new(Mutex::new(FakeState::new()));
    let mut ai = ai_with(&state, config(8000, 1, 100));
    ai.set_source(InputSource::Mic).expect("mic");
    lock(&state).fail_device_once = true;
    assert!(matches!(
        ai.set_source(InputSource::LineIn),
        Err(AudioError::Io(_))
    ));
    lock(&state).log.clear();
    ai.set_source(InputSource::Mic).expect("restore mic");
    assert_eq!(
        &lock(&state).log[..],
        ["set_sources:2", "set_device:1"].map(String::from)
    );
}

#[test]
fn test_ai_read_error_retains_partial_period() {
    let state = Arc::new(Mutex::new(FakeState::new()));
    lock(&state).features.actual_rate = 8_000;
    lock(&state).data = mono_samples(0..2048);
    lock(&state).read_chunk = 1000;
    lock(&state).fail_read_after = Some(1);
    let mut ai = ai_with(&state, config(8000, 1, 100));
    ai.start().expect("start");
    assert!(matches!(
        ai.read_frame(Some(Duration::ZERO)),
        Err(AudioError::Io(_))
    ));
    let frame = ai
        .read_frame(Some(Duration::from_millis(50)))
        .expect("frame after retained partial read");
    assert_eq!(frame.data, (0..800).collect::<Vec<i16>>());
}

#[test]
fn test_ai_is_send() {
    assert_send::<Ai>();
}
