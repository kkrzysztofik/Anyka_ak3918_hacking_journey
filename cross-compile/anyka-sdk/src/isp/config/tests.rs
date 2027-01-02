use super::*;
use crate::isp::IspError;
use crate::isp::SensorCfg;
use crate::isp::modules::{
    MODULE_HEADER_SIZE, MODULE_MAX_SIZE, MODULE_SPECS, SENSOR_MODULE_ID, spec,
};
use std::io;
use std::path::{Path, PathBuf};

const SENSOR_ID: u32 = 0x1084;
const STYLE_ID: u8 = 0;
const HEADER_SIZE: usize = 512;

fn header(subfile_id: u8, version: u32, sensor_id: u32, style_id: u8) -> Vec<u8> {
    let mut header = vec![0u8; HEADER_SIZE];
    header[0..4].copy_from_slice(&version.to_le_bytes());
    header[20..24].copy_from_slice(&sensor_id.to_le_bytes());
    header[24..26].copy_from_slice(&2023u16.to_le_bytes());
    header[26] = 3;
    header[27] = 24;
    header[28] = 13;
    header[29] = 56;
    header[30] = 4;
    header[31] = subfile_id;
    header[32] = style_id;
    header
}

fn module_block(id: u16, len: u16, fill: u8) -> Vec<u8> {
    let mut block = vec![fill; usize::from(len)];
    block[0..2].copy_from_slice(&id.to_le_bytes());
    block[2..4].copy_from_slice(&len.to_le_bytes());
    block
}

fn raw_module(id: u16, declared_len: u16, actual_len: usize) -> Vec<u8> {
    let mut block = vec![0u8; actual_len];
    block[0..2].copy_from_slice(&id.to_le_bytes());
    block[2..4].copy_from_slice(&declared_len.to_le_bytes());
    block
}

fn subfile_with_modules(
    id: u8,
    version: u32,
    modules: Vec<Vec<u8>>,
    sensor_regs: &[u8],
) -> Vec<u8> {
    let mut out = header(id, version, SENSOR_ID, STYLE_ID);
    for module in modules {
        out.extend_from_slice(&module);
    }
    out.extend_from_slice(&SENSOR_MODULE_ID.to_le_bytes());
    out.extend_from_slice(&(sensor_regs.len() as u16).to_le_bytes());
    out.extend_from_slice(sensor_regs);
    let total = out.len() as u32;
    out[36..40].copy_from_slice(&total.to_le_bytes());
    out
}

fn subfile(id: u8, version: u32, fill: u8, sensor_regs: &[u8]) -> Vec<u8> {
    let modules = MODULE_SPECS
        .iter()
        .map(|spec| module_block(spec.id, spec.len, fill))
        .collect();
    subfile_with_modules(id, version, modules, sensor_regs)
}

fn parse_day(file: &[u8], message: &str) -> DayConfig {
    let subfiles = parse_config(file, SENSOR_ID, STYLE_ID).expect(message);
    let (_, day) = subfiles
        .into_iter()
        .find(|(id, _)| *id == 0)
        .expect("day subfile");
    day
}

#[test]
fn test_parse_config_selects_day_subfile() {
    let regs = [0x11, 0x22, 0x33, 0x44];
    let mut file = subfile(0, 4, 0xAA, &regs);
    file.extend_from_slice(&subfile(1, 4, 0xBB, &regs));
    let day = parse_day(&file, "day config");
    assert_eq!(day.version, 4);
    assert_eq!(day.modules.len(), 24);
    for (index, module) in day.modules.iter().enumerate() {
        assert_eq!(module.bytes.len(), usize::from(MODULE_SPECS[index].len));
    }
    assert!(day.modules[0].bytes[4..].iter().all(|byte| *byte == 0xAA));
    assert_eq!(day.modules[1].bytes[4], 0xAA);
    assert_eq!(day.sensor_regs, regs);
}

#[test]
fn test_parse_config_requires_two_subfiles_and_day() {
    let regs = [0x11, 0x22, 0x33, 0x44];
    let one = subfile(0, 4, 0xAA, &regs);
    let error = parse_config(&one, SENSOR_ID, STYLE_ID).expect_err("one subfile");
    assert!(matches!(error, IspError::TooFewSubfiles { count: 1 }));

    let mut no_day = subfile(1, 4, 0xAA, &regs);
    no_day.extend_from_slice(&subfile(2, 4, 0xBB, &regs));
    let error = parse_config(&no_day, SENSOR_ID, STYLE_ID).expect_err("no day subfile");
    assert!(matches!(error, IspError::MissingDaySubfile));
}

#[test]
fn test_parse_config_rejects_sensor_and_style_mismatch() {
    let regs = [0x11, 0x22, 0x33, 0x44];
    let file = subfile(0, 4, 0xAA, &regs);
    let error = parse_config(&file, 0x9999, STYLE_ID).expect_err("sensor mismatch");
    assert!(matches!(
        error,
        IspError::SensorMismatch {
            want_sensor: 0x9999,
            want_style: 0,
            got_sensor: 0x1084,
            got_style: 0,
        }
    ));
    let error = parse_config(&file, SENSOR_ID, 1).expect_err("style mismatch");
    assert!(matches!(
        error,
        IspError::SensorMismatch {
            want_sensor: 0x1084,
            want_style: 1,
            got_sensor: 0x1084,
            got_style: 0,
        }
    ));
}

#[test]
fn test_parse_config_rejects_truncated_inputs() {
    let regs = [0x11, 0x22, 0x33, 0x44];
    let mut file = subfile(0, 4, 0xAA, &regs);
    file.extend_from_slice(&subfile(1, 4, 0xBB, &regs));

    let mut header_short = file.clone();
    header_short.truncate(100);
    assert!(matches!(
        parse_config(&header_short, SENSOR_ID, STYLE_ID),
        Err(IspError::Truncated { .. })
    ));

    let mut module_short = file.clone();
    module_short.truncate(HEADER_SIZE + 100);
    assert!(matches!(
        parse_config(&module_short, SENSOR_ID, STYLE_ID),
        Err(IspError::Truncated { .. })
    ));

    let mut sensor_short = file;
    sensor_short.pop();
    assert!(matches!(
        parse_config(&sensor_short, SENSOR_ID, STYLE_ID),
        Err(IspError::Truncated { .. })
    ));
}

#[test]
fn test_parse_config_rejects_v4_bad_module_length() {
    let regs = [0x11, 0x22, 0x33, 0x44];
    let mut modules: Vec<Vec<u8>> = MODULE_SPECS
        .iter()
        .map(|spec| module_block(spec.id, spec.len, 0xAA))
        .collect();
    modules[0] = module_block(0, 187, 0);
    let mut file = subfile_with_modules(0, 4, modules.clone(), &regs);
    let mut night_modules: Vec<Vec<u8>> = MODULE_SPECS
        .iter()
        .map(|spec| module_block(spec.id, spec.len, 0xBB))
        .collect();
    night_modules[0] = module_block(0, 186, 0xBB);
    file.extend_from_slice(&subfile_with_modules(1, 4, night_modules, &regs));
    let error = parse_config(&file, SENSOR_ID, STYLE_ID).expect_err("bad v4 module length");
    assert!(matches!(
        error,
        IspError::ModuleLength {
            module_id: 0,
            actual: 187,
            expected: 186,
        }
    ));
}

#[test]
fn test_parse_config_accepts_v3_short_modules() {
    let regs = [0x11, 0x22, 0x33, 0x44];
    let mut modules: Vec<Vec<u8>> = MODULE_SPECS
        .iter()
        .map(|spec| module_block(spec.id, spec.len, 0xAA))
        .collect();
    modules[0] = module_block(0, 8, 0xCC);
    let mut file = subfile_with_modules(0, 3, modules, &regs);
    let night_modules: Vec<Vec<u8>> = MODULE_SPECS
        .iter()
        .map(|spec| module_block(spec.id, spec.len, 0xBB))
        .collect();
    file.extend_from_slice(&subfile_with_modules(1, 3, night_modules, &regs));
    let day = parse_day(&file, "v3 short module");
    assert_eq!(day.version, 3);
    assert_eq!(day.modules[0].bytes.len(), 8);
}

#[test]
fn test_parse_config_rejects_v3_bad_module_length() {
    let regs = [0x11, 0x22, 0x33, 0x44];
    let mut modules: Vec<Vec<u8>> = MODULE_SPECS
        .iter()
        .map(|spec| module_block(spec.id, spec.len, 0xAA))
        .collect();
    modules[0] = raw_module(0, 0, 4);
    let mut file = subfile_with_modules(0, 3, modules.clone(), &regs);
    let night_modules: Vec<Vec<u8>> = MODULE_SPECS
        .iter()
        .map(|spec| module_block(spec.id, spec.len, 0xBB))
        .collect();
    file.extend_from_slice(&subfile_with_modules(1, 3, night_modules.clone(), &regs));
    let error = parse_config(&file, SENSOR_ID, STYLE_ID).expect_err("v3 zero length");
    assert!(matches!(
        error,
        IspError::InvalidModuleLength {
            module_id: 0,
            length: 0
        }
    ));

    modules[0] = raw_module(0, (MODULE_MAX_SIZE + 1) as u16, 4);
    let mut file = subfile_with_modules(0, 3, modules, &regs);
    file.extend_from_slice(&subfile_with_modules(1, 3, night_modules, &regs));
    let error = parse_config(&file, SENSOR_ID, STYLE_ID).expect_err("v3 oversized length");
    assert!(matches!(
        error,
        IspError::InvalidModuleLength { module_id: 0, length } if usize::from(length) == MODULE_MAX_SIZE + 1
    ));
}

#[test]
fn test_parse_config_rejects_oversized_file() {
    let file = vec![0u8; 160 * 1024 + 1];
    let error = parse_config(&file, SENSOR_ID, STYLE_ID).expect_err("oversized file");
    assert!(matches!(
        error,
        IspError::ConfigTooLarge {
            size: 163841,
            max: 163840,
        }
    ));
}

#[test]
fn test_candidate_matches_sensor_interface() {
    assert!(candidate_matches("isp_gc1084.conf", "dvp"));
    assert!(!candidate_matches("isp_gc1084.conf", "mipi1"));
    assert!(candidate_matches("mipi_1_isp_gc1084.conf", "mipi1"));
    assert!(!candidate_matches("mipi_1_isp_gc1084.conf", "dvp"));
    assert!(!candidate_matches("mipi_1_isp_gc1084.conf", "mipi2"));
    assert!(candidate_matches("mipi_2_isp_gc1084.conf", "mipi2"));
    assert!(!candidate_matches("not_isp.conf", "dvp"));
    assert!(!candidate_matches("isp_gc1084.txt", "dvp"));
    assert!(!candidate_matches("backup_isp_gc1084.conf", "dvp"));
    assert!(!candidate_matches("isp_gc1084.conf.bak", "dvp"));
    assert!(!candidate_matches("mipi_3_isp_gc1084.conf", "mipi2"));
}

#[test]
fn test_candidates_are_sorted_by_name() {
    let ordered = sorted_candidate_paths(vec![
        (
            "mipi_2_isp_gc1084.conf".to_string(),
            PathBuf::from("/b.conf"),
        ),
        ("isp_gc1084.conf".to_string(), PathBuf::from("/a.conf")),
    ]);
    assert_eq!(
        ordered,
        vec![PathBuf::from("/a.conf"), PathBuf::from("/b.conf")]
    );
}

#[test]
fn test_bounded_read_caps_excess_input() {
    let oversized = vec![0u8; ISP_CFG_MAX_SIZE + 100];
    let data = read_bounded(std::io::Cursor::new(&oversized)).expect("bounded read");
    assert_eq!(data.len(), ISP_CFG_MAX_SIZE + 1);
}

#[test]
fn test_sensor_cfg_load_rejects_non_regular_file() {
    let error = SensorCfg::load(Path::new("/dev/null")).expect_err("non-regular file");
    assert!(matches!(error, IspError::ConfigIo { .. }));
}

#[test]
fn test_parse_style_id_is_a_raw_binary_byte() {
    assert_eq!(parse_style_id(&[]), 0);
    assert_eq!(parse_style_id(&[0]), 0);
    assert_eq!(parse_style_id(&[1]), 1);
    assert_eq!(parse_style_id(&[49]), 49);
}

#[test]
fn test_parse_sensor_id_accepts_hex() {
    assert_eq!(parse_sensor_id("0x1084\n"), Some(0x1084));
    assert_eq!(parse_sensor_id("1084"), Some(0x1084));
    assert_eq!(parse_sensor_id("nope"), None);
}

#[test]
fn test_sensor_cfg_load_reports_io_error() {
    let error = SensorCfg::load(Path::new("/does/not/exist")).expect_err("missing path");
    assert!(matches!(error, IspError::ConfigIo { .. }));
}

#[test]
fn test_module_helpers_are_imported_for_fixture_assumptions() {
    assert_eq!(MODULE_HEADER_SIZE, 4);
    assert_eq!(spec(0).map(|s| s.len), Some(186));
}

#[test]
fn test_parse_config_selects_day_second_subfile() {
    let regs = [0x11, 0x22, 0x33, 0x44];
    let mut file = subfile(1, 4, 0xAA, &regs);
    file.extend_from_slice(&subfile(0, 4, 0xBB, &regs));
    let day = parse_day(&file, "second-subfile day config");
    assert_eq!(day.modules[0].bytes[4], 0xBB);
}

#[test]
fn test_parse_config_accepts_subfile_padding() {
    let regs = [0x11, 0x22, 0x33, 0x44];
    let mut file = subfile(0, 4, 0xAA, &regs);
    let declared = (file.len() + 8) as u32;
    file[36..40].copy_from_slice(&declared.to_le_bytes());
    file.extend_from_slice(&[0x5A; 8]);
    file.extend_from_slice(&subfile(1, 4, 0xBB, &regs));
    let day = parse_day(&file, "padded config");
    assert_eq!(day.modules[0].bytes[4], 0xAA);
}

#[test]
fn test_parse_config_rejects_short_subfile_length() {
    let regs = [0x11, 0x22, 0x33, 0x44];
    let mut file = subfile(0, 4, 0xAA, &regs);
    let declared = (file.len() - 4) as u32;
    file[36..40].copy_from_slice(&declared.to_le_bytes());
    file.extend_from_slice(&subfile(1, 4, 0xBB, &regs));
    let error = parse_config(&file, SENSOR_ID, STYLE_ID).expect_err("short subfile length");
    assert!(matches!(
        error,
        IspError::InvalidSubfileLength {
            offset: 0,
            declared: value,
            minimum: _
        } if value == declared as usize
    ));
}

#[test]
fn test_sensor_interface_defaults_to_dvp_when_absent() {
    assert_eq!(
        sensor_interface_text(Ok("mipi1".to_string()), Path::new("/x")).expect("present"),
        "mipi1"
    );
    assert_eq!(
        sensor_interface_text(
            Err(io::Error::from(io::ErrorKind::NotFound)),
            Path::new("/x")
        )
        .expect("missing hint"),
        ""
    );
    assert!(matches!(
        sensor_interface_text(
            Err(io::Error::from(io::ErrorKind::PermissionDenied)),
            Path::new("/x")
        ),
        Err(IspError::ConfigIo { .. })
    ));
    assert!(candidate_matches("isp_gc1084.conf", ""));
    assert!(candidate_matches("isp_mipi_1_x.conf", "mipi1"));
}

#[test]
fn test_parse_config_retains_day_and_night_subfiles() {
    let regs = [0x11, 0x22, 0x33, 0x44];
    let mut file = subfile(0, 4, 0xAA, &regs);
    file.extend_from_slice(&subfile(1, 4, 0xBB, &regs));
    let subfiles = parse_config(&file, SENSOR_ID, STYLE_ID).expect("two subfiles");
    assert_eq!(subfiles.len(), 2);
    assert_eq!(subfiles[0].0, 0);
    assert_eq!(subfiles[1].0, 1);
    assert!(
        subfiles[0]
            .1
            .modules
            .iter()
            .all(|module| module.bytes[4..].iter().all(|byte| *byte == 0xAA))
    );
    assert!(
        subfiles[1]
            .1
            .modules
            .iter()
            .all(|module| module.bytes[4..].iter().all(|byte| *byte == 0xBB))
    );
    assert_eq!(subfiles[1].1.sensor_regs, regs);
}

#[test]
fn test_sensor_cfg_keeps_subfiles_and_exposes_day_config() {
    let regs = [0x11, 0x22, 0x33, 0x44];
    let mut file = subfile(0, 4, 0xAA, &regs);
    file.extend_from_slice(&subfile(1, 4, 0xBB, &regs));
    let subfiles = parse_config(&file, SENSOR_ID, STYLE_ID).expect("two subfiles");
    let cfg = SensorCfg::from_parts(
        PathBuf::from("/test/isp.conf"),
        SENSOR_ID,
        STYLE_ID,
        subfiles,
    );
    assert_eq!(cfg.version(), 4);
    assert_eq!(cfg.modules().len(), 24);
    assert!(cfg.modules()[0].bytes[4..].iter().all(|byte| *byte == 0xAA));
    assert_eq!(cfg.sensor_regs(), regs);
    let night = cfg.subfile(1).expect("night subfile");
    assert!(night.modules[0].bytes[4..].iter().all(|byte| *byte == 0xBB));
    assert!(cfg.subfile(2).is_none());
}
