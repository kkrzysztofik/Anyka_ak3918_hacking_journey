use super::*;
use crate::isp::modules::GOLDEN_MODULE_SPECS;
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
    assert_eq!(state.writes, expected);
    assert_eq!(state.sensor, vec![cfg.sensor_regs().to_vec()]);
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
