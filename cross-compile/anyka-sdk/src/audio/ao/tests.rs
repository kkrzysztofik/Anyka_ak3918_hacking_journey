use std::io;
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
    status_values: Vec<i32>,
    write_chunk: usize,
    written: Vec<u8>,
    fail_write: bool,
    fail_device_once: bool,
}

impl FakeState {
    fn new() -> Self {
        Self {
            log: Vec::new(),
            features: PcmFeatures::default(),
            status_values: Vec::new(),
            write_chunk: usize::MAX,
            written: Vec::new(),
            fail_write: false,
            fail_device_once: false,
        }
    }
}

/// Lock helper tolerant of poisoned state in tests.
fn lock(state: &Arc<Mutex<FakeState>>) -> std::sync::MutexGuard<'_, FakeState> {
    state
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Fake [`PcmPort`] that records calls and scripts driver responses.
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
        let rendered = match flags {
            Some(value) => value.to_string(),
            None => "null".to_string(),
        };
        lock(&self.state).log.push(format!("resume:{rendered}"));
        Ok(())
    }

    fn set_params(&mut self, params: &PcmParams) -> io::Result<()> {
        lock(&self.state).log.push(format!(
            "set_params:{}/{}/{}/{}/{}/{}/{}",
            params.rate,
            params.channels,
            params.sample_bits,
            params.period_bytes,
            params.periods,
            params.threshold,
            params.reserved,
        ));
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
        Ok(0)
    }

    fn timer(&mut self) -> io::Result<u64> {
        Ok(0)
    }

    fn status(&mut self) -> io::Result<i32> {
        lock(&self.state).log.push("status".into());
        let mut state = lock(&self.state);
        Ok(if state.status_values.is_empty() {
            0
        } else {
            state.status_values.remove(0)
        })
    }

    fn read(&mut self, _buf: &mut [u8]) -> io::Result<usize> {
        Ok(0)
    }

    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let mut state = lock(&self.state);
        if state.fail_write {
            return Err(io::Error::new(io::ErrorKind::BrokenPipe, "write failed"));
        }
        let take = buf.len().min(state.write_chunk);
        state.written.extend_from_slice(&buf[..take]);
        state.log.push(format!("write:{take}"));
        Ok(take)
    }
}

fn config(rate: u32, channels: u8) -> AoConfig {
    AoConfig::new(rate, channels)
}

fn make_ao(port: FakePort, cfg: AoConfig) -> Ao {
    Ao::with_port(Box::new(port), cfg).expect("ao")
}

#[test]
fn test_ao_config_rejects_invalid_values() {
    for rate in [7_999, 64_001] {
        assert!(matches!(
            Ao::with_port(Box::new(FakePort::new()), AoConfig::new(rate, 1)),
            Err(AudioError::UnsupportedRate(value)) if value == rate,
        ));
    }
    for channels in [0, 3] {
        assert!(matches!(
            Ao::with_port(Box::new(FakePort::new()), AoConfig::new(8_000, channels)),
            Err(AudioError::UnsupportedChannels(value)) if value == channels,
        ));
    }
    // Boundaries are accepted.
    assert!(Ao::with_port(Box::new(FakePort::new()), config(8_000, 1)).is_ok());
    assert!(Ao::with_port(Box::new(FakePort::new()), config(64_000, 2)).is_ok());
}

#[test]
fn test_ao_owner_is_exclusive() {
    let owner = AoOwner::claim().expect("first claim");
    assert!(matches!(AoOwner::claim(), Err(AudioError::AoAlreadyOpen),));
    drop(owner);
    drop(AoOwner::claim().expect("claim after drop"));
}

#[test]
fn test_ao_write_pcm_configures_lazily_and_duplicates_mono() {
    let state = Arc::new(Mutex::new(FakeState::new()));
    lock(&state).features.actual_rate = 8_000;
    let mut ao = make_ao(
        FakePort {
            state: Arc::clone(&state),
        },
        config(8_000, 1),
    );
    ao.write_pcm(&[1, 2, 3]).expect("write");
    assert_eq!(
        &lock(&state).log[..],
        [
            "set_sources:4",
            "set_device:1",
            "pause",
            "set_params:8000/2/16/4096/12/4096/0",
            "prepare",
            "get_features",
            "write:12",
            "status",
        ]
    );
    // Mono samples 1,2,3 duplicated to L/R in little-endian s16.
    assert_eq!(lock(&state).written, [1, 0, 1, 0, 2, 0, 2, 0, 3, 0, 3, 0],);
    // First poll with zero sent bytes leaves DataNotEnough.
    assert_eq!(ao.play_status().expect("status"), PlayStatus::DataNotEnough);
    // A second write does not reconfigure.
    ao.write_pcm(&[4]).expect("second write");
    assert_eq!(&lock(&state).log[8..], ["status", "write:4", "status"],);
    assert_eq!(
        lock(&state).written,
        [1, 0, 1, 0, 2, 0, 2, 0, 3, 0, 3, 0, 4, 0, 4, 0],
    );
}

#[test]
fn test_ao_write_pcm_stereo_passthrough_and_alignment() {
    let state = Arc::new(Mutex::new(FakeState::new()));
    lock(&state).features.actual_rate = 8_000;
    let mut ao = make_ao(
        FakePort {
            state: Arc::clone(&state),
        },
        config(8_000, 2),
    );
    ao.write_pcm(&[1, 2, 3, 4]).expect("write");
    assert_eq!(lock(&state).written, [1, 0, 2, 0, 3, 0, 4, 0]);
    assert!(matches!(ao.write_pcm(&[]), Err(AudioError::InvalidPcm),));
    assert!(matches!(
        ao.write_pcm(&[1, 2, 3]),
        Err(AudioError::InvalidPcm),
    ));
}

#[test]
fn test_ao_write_pcm_chunks_output_and_retries_partial_writes() {
    let state = Arc::new(Mutex::new(FakeState::new()));
    lock(&state).features.actual_rate = 8_000;
    lock(&state).write_chunk = 1_000;
    let input: Vec<i16> = (0..3_000).collect();
    let mut ao = make_ao(
        FakePort {
            state: Arc::clone(&state),
        },
        config(8_000, 1),
    );
    ao.write_pcm(&input).expect("write");
    let writes: Vec<usize> = lock(&state)
        .log
        .iter()
        .filter_map(|entry| entry.strip_prefix("write:").and_then(|n| n.parse().ok()))
        .collect();
    assert!(writes.len() > 1, "expected partial writes, got {writes:?}");
    assert!(writes.iter().all(|&n| n <= 4_096), "got {writes:?}");
    // 3000 mono samples become 12000 stereo bytes.
    let mut expected = Vec::with_capacity(12_000);
    for sample in &input {
        expected.extend_from_slice(&sample.to_le_bytes());
        expected.extend_from_slice(&sample.to_le_bytes());
    }
    assert_eq!(lock(&state).written, expected);
}

#[test]
fn test_ao_muted_first_write_skips_source() {
    let state = Arc::new(Mutex::new(FakeState::new()));
    lock(&state).features.actual_rate = 8_000;
    let mut ao = make_ao(
        FakePort {
            state: Arc::clone(&state),
        },
        config(8_000, 1),
    );
    ao.set_volume(0).expect("mute");
    ao.write_pcm(&[7]).expect("write");
    assert_eq!(
        &lock(&state).log[..],
        [
            "set_sources:0",
            "pause",
            "set_params:8000/2/16/4096/12/4096/0",
            "prepare",
            "get_features",
            "write:4",
            "status",
        ]
    );
    assert_eq!(lock(&state).written, [7, 0, 7, 0]);
}

#[test]
fn test_ao_set_volume_mutes_and_restores() {
    let state = Arc::new(Mutex::new(FakeState::new()));
    let mut ao = make_ao(
        FakePort {
            state: Arc::clone(&state),
        },
        config(8_000, 1),
    );
    ao.set_volume(3).expect("volume");
    assert_eq!(lock(&state).log, ["set_gain:2"].map(String::from));
    ao.set_volume(0).expect("mute");
    assert_eq!(&lock(&state).log[1..], ["set_sources:0"].map(String::from));
    ao.set_volume(2).expect("restore");
    assert_eq!(
        &lock(&state).log[2..],
        ["set_sources:4", "set_device:1", "set_gain:1"].map(String::from),
    );
    let before = lock(&state).log.len();
    assert!(matches!(
        ao.set_volume(7),
        Err(AudioError::InvalidOutputVolume(7)),
    ));
    assert_eq!(lock(&state).log.len(), before);
}

#[test]
fn test_ao_controls_send_speaker_reset_and_notice_end() {
    let state = Arc::new(Mutex::new(FakeState::new()));
    let mut ao = make_ao(
        FakePort {
            state: Arc::clone(&state),
        },
        config(8_000, 1),
    );
    ao.set_speaker(true).expect("speaker on");
    ao.set_speaker(false).expect("speaker off");
    ao.clear_buffer().expect("reset");
    ao.notice_frame_end().expect("notice end");
    assert_eq!(
        &lock(&state).log[..],
        ["set_speaker:1", "set_speaker:0", "reset", "notice_end"],
    );
}

#[test]
fn test_ao_play_status_ready_to_playing() {
    let state = Arc::new(Mutex::new(FakeState::new()));
    lock(&state).status_values = vec![1];
    let mut ao = make_ao(
        FakePort {
            state: Arc::clone(&state),
        },
        config(8_000, 1),
    );
    assert_eq!(ao.play_status().expect("status"), PlayStatus::Playing);
    assert_eq!(
        &lock(&state).log[..],
        ["status", "resume:null"].map(String::from)
    );
}

#[test]
fn test_ao_play_status_reaches_finished_and_resumes() {
    let state = Arc::new(Mutex::new(FakeState::new()));
    lock(&state).status_values = vec![1, 0, 1];
    let mut ao = make_ao(
        FakePort {
            state: Arc::clone(&state),
        },
        config(8_000, 1),
    );
    assert_eq!(ao.play_status().expect("status"), PlayStatus::Playing);
    assert_eq!(ao.play_status().expect("status"), PlayStatus::Finished);
    assert_eq!(ao.play_status().expect("status"), PlayStatus::Playing);
    let resumes = lock(&state)
        .log
        .iter()
        .filter(|entry| *entry == "resume:null")
        .count();
    assert_eq!(resumes, 2);

    // DataNotEnough also resumes when the driver turns active again.
    let state2 = Arc::new(Mutex::new(FakeState::new()));
    lock(&state2).status_values = vec![0, 1];
    let mut ao2 = make_ao(
        FakePort {
            state: Arc::clone(&state2),
        },
        config(8_000, 1),
    );
    assert_eq!(
        ao2.play_status().expect("status"),
        PlayStatus::DataNotEnough
    );
    assert_eq!(ao2.play_status().expect("status"), PlayStatus::Playing);
}

#[test]
fn test_ao_play_status_short_data_not_enough() {
    // Ready + inactive + fewer than 4096 sent bytes -> DataNotEnough.
    let state = Arc::new(Mutex::new(FakeState::new()));
    lock(&state).status_values = vec![0];
    let mut ao = make_ao(
        FakePort {
            state: Arc::clone(&state),
        },
        config(8_000, 1),
    );
    assert_eq!(ao.play_status().expect("status"), PlayStatus::DataNotEnough);

    // Ready + inactive + enough sent bytes stays Ready (white-box: seed the
    // count; the public write path polls before it adds bytes).
    let state2 = Arc::new(Mutex::new(FakeState::new()));
    lock(&state2).status_values = vec![0];
    let mut ao2 = make_ao(
        FakePort {
            state: Arc::clone(&state2),
        },
        config(8_000, 1),
    );
    ao2.data_sent = 4_096;
    assert_eq!(ao2.play_status().expect("status"), PlayStatus::Ready);
    assert_eq!(&lock(&state2).log[..], ["status"].map(String::from));
}

#[test]
fn test_ao_rate_mismatch_fails_before_writing() {
    let state = Arc::new(Mutex::new(FakeState::new()));
    lock(&state).features.actual_rate = 16_000;
    let mut ao = make_ao(
        FakePort {
            state: Arc::clone(&state),
        },
        config(8_000, 1),
    );
    assert!(matches!(
        ao.write_pcm(&[1]),
        Err(AudioError::RateMismatch {
            requested: 8_000,
            actual: 16_000,
        }),
    ));
    assert!(lock(&state).written.is_empty());
    // The device stays unconfigured, so a retry fails the same way.
    assert!(matches!(
        ao.write_pcm(&[1]),
        Err(AudioError::RateMismatch { .. }),
    ));
}

#[test]
fn test_ao_clock_deviation_is_accepted() {
    let state = Arc::new(Mutex::new(FakeState::new()));
    lock(&state).features.actual_rate = 8012;
    let mut ao = make_ao(
        FakePort {
            state: Arc::clone(&state),
        },
        config(8000, 1),
    );
    ao.write_pcm(&[1]).expect("write with 12 Hz clock offset");
    assert_eq!(lock(&state).written, [1, 0, 1, 0]);
}

#[test]
fn test_ao_write_failure_is_reported() {
    let state = Arc::new(Mutex::new(FakeState::new()));
    lock(&state).features.actual_rate = 8_000;
    lock(&state).fail_write = true;
    let mut ao = make_ao(
        FakePort {
            state: Arc::clone(&state),
        },
        config(8_000, 1),
    );
    assert!(matches!(ao.write_pcm(&[1, 2]), Err(AudioError::Io(_))));
    assert!(lock(&state).written.is_empty());
    // A failed write must not count toward the sent bytes.
    assert_eq!(ao.data_sent, 0);
}

#[test]
fn test_ao_zero_write_reports_write_zero() {
    let state = Arc::new(Mutex::new(FakeState::new()));
    lock(&state).features.actual_rate = 8_000;
    lock(&state).write_chunk = 0;
    let mut ao = make_ao(
        FakePort {
            state: Arc::clone(&state),
        },
        config(8000, 1),
    );
    match ao.write_pcm(&[1]) {
        Err(AudioError::Io(error)) => {
            assert_eq!(error.kind(), io::ErrorKind::WriteZero);
        }
        other => panic!("expected WriteZero, got {other:?}"),
    }
    assert_eq!(ao.data_sent, 0);
}

#[test]
fn test_ao_write_pcm_bounds_mono_chunks() {
    let state = Arc::new(Mutex::new(FakeState::new()));
    lock(&state).features.actual_rate = 8_000;
    let input: Vec<i16> = (0..3_000).collect();
    let mut ao = make_ao(
        FakePort {
            state: Arc::clone(&state),
        },
        config(8000, 1),
    );
    ao.write_pcm(&input).expect("write");
    let writes: Vec<usize> = lock(&state)
        .log
        .iter()
        .filter_map(|entry| entry.strip_prefix("write:").and_then(|n| n.parse().ok()))
        .collect();
    assert_eq!(writes, vec![4096, 4096, 3808]);
}

#[test]
fn test_ao_unmute_device_failure_retries_routing() {
    let state = Arc::new(Mutex::new(FakeState::new()));
    lock(&state).features.actual_rate = 8_000;
    let mut ao = make_ao(
        FakePort {
            state: Arc::clone(&state),
        },
        config(8000, 1),
    );
    ao.set_volume(0).expect("mute");
    lock(&state).fail_device_once = true;
    assert!(matches!(ao.set_volume(2), Err(AudioError::Io(_))));
    lock(&state).log.clear();
    ao.set_volume(2).expect("retry");
    assert_eq!(
        &lock(&state).log[..],
        ["set_sources:4", "set_device:1", "set_gain:1"].map(String::from)
    );
}

#[test]
fn test_ao_write_pcm_polls_and_resumes_between_chunks() {
    let state = Arc::new(Mutex::new(FakeState::new()));
    lock(&state).features.actual_rate = 8_000;
    lock(&state).status_values = vec![1, 1];
    let input: Vec<i16> = (0..2048).collect();
    let mut ao = make_ao(
        FakePort {
            state: Arc::clone(&state),
        },
        config(8000, 1),
    );
    ao.write_pcm(&input).expect("write");
    assert_eq!(
        &lock(&state).log[6..],
        [
            "write:4096",
            "status",
            "resume:null",
            "write:4096",
            "status"
        ]
        .map(String::from)
    );
    assert_eq!(ao.data_sent, 8192);
}

#[test]
fn test_ao_is_send() {
    assert_send::<Ao>();
}
