use super::*;
use crate::isp::modules::GOLDEN_MODULE_SPECS;
use crate::sys::isp::{
    AK_ISP_GET_AE, AK_ISP_GET_FRAME_RATE, AK_ISP_GET_SENSOR_FPS, AK_ISP_SET_AE,
    AK_ISP_SET_SENSOR_FPS, IspFrameRateAttr, attr_to_bytes,
};
use std::collections::HashMap;
use std::io;
use std::sync::{Arc, Mutex};

#[derive(Debug, Clone, PartialEq, Eq)]
struct ModuleCall {
    command: u32,
    payload: Vec<u8>,
}

#[derive(Default)]
struct FakeState {
    writes: Vec<ModuleCall>,
    reads: HashMap<u32, Vec<u8>>,
    sensor: Vec<Vec<u8>>,
    refs: Vec<Isp3dNrRef>,
    flip_mirror: Vec<IspFlipMirror>,
    fail_command: Option<(u32, i32)>,
    fail_sensor: bool,
    fail_ref: bool,
}

struct FakeIsp {
    state: Arc<Mutex<FakeState>>,
}

impl FakeIsp {
    fn new() -> (Self, Arc<Mutex<FakeState>>) {
        let state = Arc::new(Mutex::new(FakeState::default()));
        state
            .lock()
            .expect("fake state")
            .reads
            .insert(AK_ISP_GET_FRAME_RATE, attr_to_bytes(&valid_frame_rate()));
        (
            Self {
                state: Arc::clone(&state),
            },
            state,
        )
    }
}

impl IspPort for FakeIsp {
    fn write_module(&mut self, command: u32, payload: &[u8]) -> io::Result<()> {
        let mut state = self.state.lock().expect("fake state");
        if let Some((fail_command, errno)) = state.fail_command
            && fail_command == command
        {
            return Err(io::Error::from_raw_os_error(errno));
        }
        state.writes.push(ModuleCall {
            command,
            payload: payload.to_vec(),
        });
        Ok(())
    }

    fn load_sensor(&mut self, registers: &[u8]) -> io::Result<()> {
        let mut state = self.state.lock().expect("fake state");
        if state.fail_sensor {
            return Err(io::Error::from_raw_os_error(libc::EINVAL));
        }
        state.sensor.push(registers.to_vec());
        Ok(())
    }

    fn set_3d_nr_ref(&mut self, attr: &Isp3dNrRef) -> io::Result<()> {
        let mut state = self.state.lock().expect("fake state");
        if state.fail_ref {
            return Err(io::Error::from_raw_os_error(libc::EINVAL));
        }
        state.refs.push(*attr);
        Ok(())
    }

    fn set_flip_mirror(&mut self, info: &IspFlipMirror) -> io::Result<()> {
        self.state
            .lock()
            .expect("fake state")
            .flip_mirror
            .push(*info);
        Ok(())
    }

    fn isp_ioctl_read(&mut self, command: u32, out: &mut [u8]) -> io::Result<()> {
        let state = self.state.lock().expect("fake state");
        match state.reads.get(&command) {
            Some(buffer) if buffer.len() == out.len() => {
                out.copy_from_slice(buffer);
                Ok(())
            }
            Some(_) => Err(io::Error::from_raw_os_error(libc::EINVAL)),
            None => Err(io::Error::from_raw_os_error(libc::ENOTTY)),
        }
    }

    fn isp_ioctl_write(&mut self, command: u32, data: &[u8]) -> io::Result<()> {
        let mut state = self.state.lock().expect("fake state");
        if let Some((fail_command, errno)) = state.fail_command
            && fail_command == command
        {
            return Err(io::Error::from_raw_os_error(errno));
        }
        state.writes.push(ModuleCall {
            command,
            payload: data.to_vec(),
        });
        Ok(())
    }
}

#[test]
fn test_sensor_cfg_clone_shares_module_data() {
    let cfg = fixture_cfg(4);
    let clone = cfg.clone();
    assert!(std::ptr::eq(
        cfg.modules().as_ptr(),
        clone.modules().as_ptr()
    ));
}

#[test]
fn test_isp_start_writes_modules_in_order_and_loads_sensor() {
    let cfg = fixture_cfg(4);
    let (fake, state) = FakeIsp::new();
    let (_session, diagnostics) = start(&cfg, Box::new(fake)).expect("start ISP");
    assert!(diagnostics.is_empty());
    let state = state.lock().expect("fake state");
    let mut expected = Vec::new();
    for (id, _len, writes) in GOLDEN_MODULE_SPECS {
        let module = cfg
            .modules()
            .iter()
            .find(|module| module.id == *id)
            .expect("golden module");
        for (command, offset, len) in *writes {
            let begin = usize::from(*offset);
            let end = begin + usize::from(*len);
            expected.push(ModuleCall {
                command: *command,
                payload: module.bytes[begin..end].to_vec(),
            });
        }
    }
    expected.push(ModuleCall {
        command: AK_ISP_SET_SENSOR_FPS,
        payload: valid_frame_rate()
            .hight_light_frame_rate
            .to_le_bytes()
            .to_vec(),
    });
    assert_eq!(state.writes, expected);
    assert_eq!(state.sensor, vec![cfg.sensor_regs().to_vec()]);
}

fn valid_frame_rate() -> IspFrameRateAttr {
    IspFrameRateAttr {
        hight_light_frame_rate: 15,
        hight_light_max_exp_time: 1500,
        hight_light_to_low_light_gain: 24,
        low_light_frame_rate: 15,
        low_light_max_exp_time: 1500,
        low_light_to_hight_light_gain: 24,
    }
}

#[test]
fn test_isp_start_sets_sensor_fps_from_high_rate() {
    let cfg = fixture_cfg(4);
    let (fake, state) = FakeIsp::new();
    let mut fps = valid_frame_rate();
    fps.hight_light_frame_rate = 30;
    fps.low_light_frame_rate = 10;
    state
        .lock()
        .expect("fake state")
        .reads
        .insert(AK_ISP_GET_FRAME_RATE, attr_to_bytes(&fps));
    let (_session, diagnostics) = start(&cfg, Box::new(fake)).expect("start ISP");
    assert!(diagnostics.is_empty());
    let state = state.lock().expect("fake state");
    assert_eq!(
        state.writes.last().expect("fps write"),
        &ModuleCall {
            command: AK_ISP_SET_SENSOR_FPS,
            payload: 30i32.to_le_bytes().to_vec(),
        }
    );
}

#[test]
fn test_isp_start_rejects_invalid_sensor_fps_config() {
    let cfg = fixture_cfg(4);
    let (fake, state) = FakeIsp::new();
    let mut fps = valid_frame_rate();
    fps.hight_light_frame_rate = 3;
    state
        .lock()
        .expect("fake state")
        .reads
        .insert(AK_ISP_GET_FRAME_RATE, attr_to_bytes(&fps));
    let result = start(&cfg, Box::new(fake));
    assert!(matches!(result, Err(IspError::ControlRejected(_))));
    assert!(
        !state
            .lock()
            .expect("fake state")
            .writes
            .iter()
            .any(|call| call.command == AK_ISP_SET_SENSOR_FPS)
    );
}

#[test]
fn test_isp_start_reports_sensor_fps_write_failure() {
    let cfg = fixture_cfg(4);
    let (fake, state) = FakeIsp::new();
    state.lock().expect("fake state").fail_command = Some((AK_ISP_SET_SENSOR_FPS, libc::EINVAL));
    let result = start(&cfg, Box::new(fake));
    assert!(matches!(
        result,
        Err(IspError::Ioctl {
            operation: "AK_ISP_SET_SENSOR_FPS",
            ..
        })
    ));
}

#[test]
fn test_isp_start_records_nonfatal_module_failure() {
    let cfg = fixture_cfg(4);
    let (fake, state) = FakeIsp::new();
    state.lock().expect("fake state").fail_command = Some((0x4004_4906, libc::EINVAL));
    let (_session, diagnostics) = start(&cfg, Box::new(fake)).expect("start ISP");
    assert_eq!(
        diagnostics,
        vec![IspDiagnostic {
            module_id: 5,
            command: 0x4004_4906,
            errno: 22,
        }]
    );
    let state = state.lock().expect("fake state");
    assert!(state.writes.iter().any(|call| call.command == 0x4004_490e));
    assert_eq!(state.sensor.len(), 1);
}

#[test]
fn test_isp_start_fails_on_sensor_load() {
    let cfg = fixture_cfg(4);
    let (fake, state) = FakeIsp::new();
    state.lock().expect("fake state").fail_sensor = true;
    let result = start(&cfg, Box::new(fake));
    assert!(matches!(
        result,
        Err(IspError::Ioctl {
            operation: "AK_ISP_INIT_SENSOR_DEV",
            ..
        })
    ));
}

#[test]
fn test_isp_start_zero_extends_v3_module() {
    let mut cfg = fixture_cfg(3);
    cfg.subfiles_mut()[0].1.modules[0].bytes.truncate(8);
    let original_payload = cfg.modules()[0].bytes[4..8].to_vec();
    let (fake, state) = FakeIsp::new();
    let (_session, diagnostics) = start(&cfg, Box::new(fake)).expect("start v3 ISP");
    assert!(diagnostics.is_empty());
    let state = state.lock().expect("fake state");
    let first = state.writes.first().expect("first write");
    assert_eq!(first.command, 0x4004_4902);
    assert_eq!(first.payload.len(), 182);
    assert_eq!(&first.payload[..4], original_payload.as_slice());
    assert!(first.payload[4..].iter().all(|byte| *byte == 0));
}

#[test]
fn test_isp_set_3d_nr_ref_uses_reference_command() {
    let cfg = fixture_cfg(4);
    let (fake, state) = FakeIsp::new();
    let (mut session, _) = start(&cfg, Box::new(fake)).expect("start ISP");
    let attr = Isp3dNrRef {
        y_addr: 0x8000_0000,
        y_size: 2_457_600,
        u_addr: 0x8025_8000,
        u_size: 614_400,
        v_addr: 0x802e_e000,
        v_size: 614_400,
    };
    session.set_3d_nr_ref(&attr).expect("set 3d nr ref");
    assert_eq!(state.lock().expect("fake state").refs, vec![attr]);
    state.lock().expect("fake state").fail_ref = true;
    let error = session.set_3d_nr_ref(&attr).expect_err("failing 3d nr ref");
    assert!(matches!(
        error,
        IspError::Ioctl {
            operation: "AK_ISP_SET_3D_NR_REF",
            ..
        }
    ));
}

#[test]
fn test_isp_start_clears_anti_flicker_before_power_hz_recompute() {
    let mut cfg = fixture_cfg(4);
    // EXP module: pin exp_step = 1 so a missing startup clear (the vendor
    // memsets the anti-flicker cache at the end of module init) would
    // suppress the power-hz exposure-step recompute.
    let module = cfg.subfiles_mut()[0]
        .1
        .modules
        .iter_mut()
        .find(|module| module.id == 20)
        .expect("EXP module");
    module.bytes[68..72].copy_from_slice(&1u32.to_le_bytes());
    let (fake, state) = FakeIsp::new();
    {
        let mut fake_state = state.lock().expect("fake state");
        fake_state
            .reads
            .insert(AK_ISP_GET_SENSOR_FPS, 25i32.to_le_bytes().to_vec());
        let mut ae = vec![0u8; 204];
        ae[0..4].copy_from_slice(&1200u32.to_le_bytes()); // exp_time_max
        ae[32..36].copy_from_slice(&999u32.to_le_bytes()); // exp_step
        fake_state.reads.insert(AK_ISP_GET_AE, ae);
    }
    let (mut session, diagnostics) = start(&cfg, Box::new(fake)).expect("start ISP");
    assert!(diagnostics.is_empty());
    session.set_isp_power_hz(60).expect("60 Hz");
    let writes = state.lock().expect("fake state").writes.clone();
    let ae_write = writes
        .iter()
        .rev()
        .find(|call| call.command == AK_ISP_SET_AE)
        .expect("AE write");
    // With the startup clear in place, 60 Hz recomputes 1200*25/120 = 250;
    // without it the cached step 1 would pass the read value 999 through.
    assert_eq!(
        u32::from_le_bytes(ae_write.payload[32..36].try_into().expect("step")),
        250
    );
}
