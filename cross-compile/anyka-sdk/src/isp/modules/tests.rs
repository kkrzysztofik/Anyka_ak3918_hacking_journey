use super::*;
use crate::isp::IspError;

type ModuleRow = (u16, u16, Vec<(u32, u16, u16)>);

#[test]
fn test_module_specs_match_reference_table() {
    let actual: Vec<ModuleRow> = MODULE_SPECS
        .iter()
        .map(|spec| {
            (
                spec.id,
                spec.len,
                spec.writes
                    .iter()
                    .map(|write| (write.command, write.offset, write.len))
                    .collect(),
            )
        })
        .collect();
    let expected: Vec<ModuleRow> = GOLDEN_MODULE_SPECS
        .iter()
        .map(|(id, len, writes)| (*id, *len, writes.to_vec()))
        .collect();
    assert_eq!(actual, expected);
}

#[test]
fn test_module_writes_fit_module_length() {
    for spec in &MODULE_SPECS {
        for write in spec.writes {
            assert!(write.offset >= MODULE_HEADER_SIZE as u16);
            assert!(
                u32::from(write.offset) + u32::from(write.len) <= u32::from(spec.len),
                "module {} write overruns its buffer",
                spec.id
            );
        }
    }
}

#[test]
fn test_sensor_module_id_matches_reference() {
    assert_eq!(SENSOR_MODULE_ID, 28);
    assert_eq!(MODULE_COUNT, 24);
    assert_eq!(MODULE_HEADER_SIZE, 4);
    assert_eq!(MODULE_MAX_SIZE, 12 * 1024);
    assert_eq!(MODULE_SPECS.len(), MODULE_COUNT);
}

#[test]
fn test_normalize_module_zero_extends_v3() {
    let summary = spec(0).expect("module 0");
    let input = [0, 0, 8, 0, 0xAA, 0xBB, 0xCC, 0xDD];
    let output = normalize_module(0, &input, 3, summary).expect("v3 module");
    assert_eq!(output.len(), 186);
    assert_eq!(&output[0..4], &[0, 0, 0xBA, 0]);
    assert_eq!(&output[4..8], &[0xAA, 0xBB, 0xCC, 0xDD]);
    assert!(output[8..].iter().all(|byte| *byte == 0));
}

#[test]
fn test_normalize_module_preserves_equal_length_v3() {
    let summary = spec(0).expect("module 0");
    let input = vec![0x5A; 186];
    let output = normalize_module(0, &input, 3, summary).expect("equal-length v3 module");
    assert_eq!(output, input);
}

#[test]
fn test_normalize_module_rejects_short_v3() {
    let summary = spec(0).expect("module 0");
    let error = normalize_module(0, &[0, 0, 8], 3, summary).expect_err("short v3 module");
    assert!(matches!(
        error,
        IspError::InvalidModuleLength {
            module_id: 0,
            length: 3
        }
    ));
}

#[test]
fn test_normalize_module_rejects_unknown_version() {
    let summary = spec(0).expect("module 0");
    let error = normalize_module(0, &[0; 186], 5, summary).expect_err("unknown version");
    assert!(matches!(error, IspError::UnsupportedVersion(5)));
}
