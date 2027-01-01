use super::*;
use crate::isp::IspError;

type GoldenWrite = (u32, u16, u16);
type GoldenModule = (u16, u16, &'static [GoldenWrite]);
type ModuleRow = (u16, u16, Vec<GoldenWrite>);

// Values were independently checked with the ARM cross-gcc against the
// vendored vendor headers; this table locks the transcription against edits.
const GOLDEN: &[GoldenModule] = &[
    (0, 186, &[(0x4004_4902, 4, 182)]),
    (1, 192, &[(0x4004_4904, 4, 188)]),
    (2, 876, &[(0x4004_490a, 4, 872)]),
    (3, 2268, &[(0x4004_490c, 4, 1782), (0x4004_492b, 1786, 482)]),
    (4, 1128, &[(0x4004_492f, 4, 1124)]),
    (5, 86, &[(0x4004_4906, 4, 82)]),
    (6, 22, &[(0x4004_490e, 4, 18)]),
    (7, 876, &[(0x4004_491a, 4, 872)]),
    (8, 136, &[(0x4004_4912, 4, 132)]),
    (9, 106, &[(0x4004_4936, 4, 102)]),
    (10, 9966, &[(0x4004_491b, 4, 9962)]),
    (
        11,
        11096,
        &[(0x4004_4925, 4, 11062), (0x4004_4927, 11066, 30)],
    ),
    (12, 206, &[(0x4004_493b, 4, 202)]),
    (13, 64, &[(0x4004_4939, 4, 60)]),
    (14, 6, &[(0x4004_493f, 4, 2)]),
    (15, 14, &[(0x4004_4941, 4, 10)]),
    (16, 4188, &[(0x4004_4910, 4, 82)]),
    (17, 260, &[(0x4004_495e, 4, 256)]),
    (18, 46, &[(0x4004_4960, 4, 42)]),
    (
        19,
        528,
        &[
            (0x4004_4953, 4, 2),
            (0x4004_4963, 6, 12),
            (0x4004_4955, 18, 184),
            (0x4004_4973, 204, 324),
        ],
    ),
    (
        20,
        240,
        &[
            (0x4004_4943, 4, 2),
            (0x4004_4946, 6, 2),
            (0x4004_4949, 8, 2),
            (0x4004_494c, 10, 2),
            (0x4004_494e, 12, 24),
            (0x4004_4950, 36, 204),
        ],
    ),
    (21, 38, &[(0x4004_496e, 4, 34)]),
    (22, 306, &[(0x4004_4975, 4, 302)]),
    (23, 996, &[(0x4004_4977, 4, 992)]),
];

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
    let expected: Vec<ModuleRow> = GOLDEN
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
