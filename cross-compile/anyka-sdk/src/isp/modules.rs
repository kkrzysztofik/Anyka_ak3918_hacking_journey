// SPDX-License-Identifier: GPL-3.0-or-later
//! ISP module write table and v3 payload normalization.

use super::IspError;

pub(crate) const MODULE_COUNT: usize = 24;
pub(crate) const SENSOR_MODULE_ID: u16 = 28;
pub(crate) const MODULE_HEADER_SIZE: usize = 4;
pub(crate) const MODULE_MAX_SIZE: usize = 12 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ModuleWrite {
    pub(crate) command: u32,
    pub(crate) offset: u16,
    pub(crate) len: u16,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ModuleSpec {
    pub(crate) id: u16,
    pub(crate) len: u16,
    pub(crate) writes: &'static [ModuleWrite],
}

const fn w(command: u32, offset: u16, len: u16) -> ModuleWrite {
    ModuleWrite {
        command,
        offset,
        len,
    }
}

pub(crate) static MODULE_SPECS: [ModuleSpec; MODULE_COUNT] = [
    ModuleSpec {
        id: 0,
        len: 186,
        writes: &[w(0x4004_4902, 4, 182)],
    },
    ModuleSpec {
        id: 1,
        len: 192,
        writes: &[w(0x4004_4904, 4, 188)],
    },
    ModuleSpec {
        id: 2,
        len: 876,
        writes: &[w(0x4004_490a, 4, 872)],
    },
    ModuleSpec {
        id: 3,
        len: 2268,
        writes: &[w(0x4004_490c, 4, 1782), w(0x4004_492b, 1786, 482)],
    },
    ModuleSpec {
        id: 4,
        len: 1128,
        writes: &[w(0x4004_492f, 4, 1124)],
    },
    ModuleSpec {
        id: 5,
        len: 86,
        writes: &[w(0x4004_4906, 4, 82)],
    },
    ModuleSpec {
        id: 6,
        len: 22,
        writes: &[w(0x4004_490e, 4, 18)],
    },
    ModuleSpec {
        id: 7,
        len: 876,
        writes: &[w(0x4004_491a, 4, 872)],
    },
    ModuleSpec {
        id: 8,
        len: 136,
        writes: &[w(0x4004_4912, 4, 132)],
    },
    ModuleSpec {
        id: 9,
        len: 106,
        writes: &[w(0x4004_4936, 4, 102)],
    },
    ModuleSpec {
        id: 10,
        len: 9966,
        writes: &[w(0x4004_491b, 4, 9962)],
    },
    ModuleSpec {
        id: 11,
        len: 11096,
        writes: &[w(0x4004_4925, 4, 11062), w(0x4004_4927, 11066, 30)],
    },
    ModuleSpec {
        id: 12,
        len: 206,
        writes: &[w(0x4004_493b, 4, 202)],
    },
    ModuleSpec {
        id: 13,
        len: 64,
        writes: &[w(0x4004_4939, 4, 60)],
    },
    ModuleSpec {
        id: 14,
        len: 6,
        writes: &[w(0x4004_493f, 4, 2)],
    },
    ModuleSpec {
        id: 15,
        len: 14,
        writes: &[w(0x4004_4941, 4, 10)],
    },
    ModuleSpec {
        id: 16,
        len: 4188,
        writes: &[w(0x4004_4910, 4, 82)],
    },
    ModuleSpec {
        id: 17,
        len: 260,
        writes: &[w(0x4004_495e, 4, 256)],
    },
    ModuleSpec {
        id: 18,
        len: 46,
        writes: &[w(0x4004_4960, 4, 42)],
    },
    ModuleSpec {
        id: 19,
        len: 528,
        writes: &[
            w(0x4004_4953, 4, 2),
            w(0x4004_4963, 6, 12),
            w(0x4004_4955, 18, 184),
            w(0x4004_4973, 204, 324),
        ],
    },
    ModuleSpec {
        id: 20,
        len: 240,
        writes: &[
            w(0x4004_4943, 4, 2),
            w(0x4004_4946, 6, 2),
            w(0x4004_4949, 8, 2),
            w(0x4004_494c, 10, 2),
            w(0x4004_494e, 12, 24),
            w(0x4004_4950, 36, 204),
        ],
    },
    ModuleSpec {
        id: 21,
        len: 38,
        writes: &[w(0x4004_496e, 4, 34)],
    },
    ModuleSpec {
        id: 22,
        len: 306,
        writes: &[w(0x4004_4975, 4, 302)],
    },
    ModuleSpec {
        id: 23,
        len: 996,
        writes: &[w(0x4004_4977, 4, 992)],
    },
];

pub(crate) fn spec(module_id: u16) -> Option<&'static ModuleSpec> {
    MODULE_SPECS
        .get(module_id as usize)
        .filter(|spec| spec.id == module_id)
}

pub(crate) fn normalize_module(
    module_id: u16,
    bytes: &[u8],
    version: u32,
    summary: &ModuleSpec,
) -> Result<Vec<u8>, IspError> {
    match version {
        4 => {
            if bytes.len() != usize::from(summary.len) {
                return Err(IspError::ModuleLength {
                    module_id,
                    actual: bytes.len() as u16,
                    expected: summary.len,
                });
            }
            Ok(bytes.to_vec())
        }
        3 => {
            if bytes.len() < MODULE_HEADER_SIZE || bytes.len() > MODULE_MAX_SIZE {
                return Err(IspError::InvalidModuleLength {
                    module_id,
                    length: bytes.len() as u16,
                });
            }
            if bytes.len() == usize::from(summary.len) {
                return Ok(bytes.to_vec());
            }
            let mut output = vec![0u8; usize::from(summary.len)];
            let payload = (bytes.len() - MODULE_HEADER_SIZE)
                .min(usize::from(summary.len) - MODULE_HEADER_SIZE);
            output[..MODULE_HEADER_SIZE].copy_from_slice(&bytes[..MODULE_HEADER_SIZE]);
            output[MODULE_HEADER_SIZE..MODULE_HEADER_SIZE + payload]
                .copy_from_slice(&bytes[MODULE_HEADER_SIZE..MODULE_HEADER_SIZE + payload]);
            output[2..4].copy_from_slice(&summary.len.to_le_bytes());
            Ok(output)
        }
        _ => Err(IspError::UnsupportedVersion(version)),
    }
}

#[cfg(test)]
pub(crate) type GoldenWrite = (u32, u16, u16);
#[cfg(test)]
pub(crate) type GoldenModule = (u16, u16, &'static [GoldenWrite]);

// Values were independently checked with the ARM cross-gcc against the
// vendored vendor headers; this table locks the transcription against edits.
#[cfg(test)]
pub(crate) const GOLDEN_MODULE_SPECS: &[GoldenModule] = &[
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

#[cfg(test)]
mod tests;
