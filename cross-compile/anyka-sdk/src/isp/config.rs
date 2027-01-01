// SPDX-License-Identifier: GPL-3.0-or-later
//! Pure parsing and selection of the sensor ISP configuration file.

use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};

use super::modules::{MODULE_COUNT, MODULE_HEADER_SIZE, MODULE_MAX_SIZE, SENSOR_MODULE_ID, spec};
use super::{IspError, ModuleBlock, SensorCfg};

const ISP_CFG_MAX_SIZE: usize = 160 * 1024;
const HEADER_SIZE: usize = 512;
const MAX_SUBFILES: usize = 5;
const DAY_SUBFILE_ID: u8 = 0;
const SENSOR_ID_PATH: &str = "/sys/ak_info_dump/sensor_id";
const SENSOR_IF_PATH: &str = "/sys/ak_info_dump/sensor_if";
const STYLE_ID_PATH: &str = "/etc/jffs2/styleId";

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DayConfig {
    pub(crate) version: u32,
    pub(crate) modules: Vec<ModuleBlock>,
    pub(crate) sensor_regs: Vec<u8>,
}

impl SensorCfg {
    /// Loads a configuration from a regular file or selects the matching file
    /// in a directory using the camera's sensor and style identifiers.
    ///
    /// Directory candidates are tried in sorted file-name order; files larger
    /// than 160 KiB and non-regular paths are rejected before parsing.
    pub fn load(path: &Path) -> Result<Self, IspError> {
        let metadata = fs::metadata(path).map_err(|source| IspError::ConfigIo {
            path: path.to_path_buf(),
            source,
        })?;
        if metadata.is_dir() {
            load_from_directory(path)
        } else if metadata.is_file() {
            load_from_file(path)
        } else {
            Err(IspError::ConfigIo {
                path: path.to_path_buf(),
                source: io::Error::new(io::ErrorKind::InvalidInput, "not a regular file"),
            })
        }
    }
}

fn read_bounded<R: Read>(reader: R) -> io::Result<Vec<u8>> {
    let mut data = Vec::new();
    reader
        .take((ISP_CFG_MAX_SIZE + 1) as u64)
        .read_to_end(&mut data)?;
    Ok(data)
}

fn read_config_file(path: &Path) -> Result<Vec<u8>, IspError> {
    let file = fs::File::open(path).map_err(|source| IspError::ConfigIo {
        path: path.to_path_buf(),
        source,
    })?;
    let metadata = file.metadata().map_err(|source| IspError::ConfigIo {
        path: path.to_path_buf(),
        source,
    })?;
    if !metadata.is_file() {
        return Err(IspError::ConfigIo {
            path: path.to_path_buf(),
            source: io::Error::new(io::ErrorKind::InvalidInput, "not a regular file"),
        });
    }
    let size = usize::try_from(metadata.len()).unwrap_or(usize::MAX);
    if size > ISP_CFG_MAX_SIZE {
        return Err(IspError::ConfigTooLarge {
            size,
            max: ISP_CFG_MAX_SIZE,
        });
    }
    let data = read_bounded(file).map_err(|source| IspError::ConfigIo {
        path: path.to_path_buf(),
        source,
    })?;
    if data.len() > ISP_CFG_MAX_SIZE {
        return Err(IspError::ConfigTooLarge {
            size: data.len(),
            max: ISP_CFG_MAX_SIZE,
        });
    }
    Ok(data)
}

fn load_from_file(path: &Path) -> Result<SensorCfg, IspError> {
    let sensor_id = read_sensor_id()?;
    let style_id = read_style_id()?;
    let data = read_config_file(path)?;
    let day = parse_config(&data, sensor_id, style_id)?;
    Ok(SensorCfg::from_parts(
        path.to_path_buf(),
        day.version,
        sensor_id,
        style_id,
        day.modules,
        day.sensor_regs,
    ))
}

fn load_from_directory(path: &Path) -> Result<SensorCfg, IspError> {
    let sensor_id = read_sensor_id()?;
    let style_id = read_style_id()?;
    let sensor_if = sensor_interface_text(
        fs::read_to_string(SENSOR_IF_PATH),
        Path::new(SENSOR_IF_PATH),
    )?;
    let entries = fs::read_dir(path).map_err(|source| IspError::ConfigIo {
        path: path.to_path_buf(),
        source,
    })?;
    let mut candidates = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|source| IspError::ConfigIo {
            path: path.to_path_buf(),
            source,
        })?;
        let file_type = entry.file_type().map_err(|source| IspError::ConfigIo {
            path: entry.path(),
            source,
        })?;
        if !file_type.is_file() {
            continue;
        }
        let file_name = entry.file_name().to_string_lossy().into_owned();
        if candidate_matches(&file_name, sensor_if.trim()) {
            candidates.push((file_name, entry.path()));
        }
    }
    for candidate_path in sorted_candidate_paths(candidates) {
        let data = match read_config_file(&candidate_path) {
            Ok(data) => data,
            Err(IspError::ConfigTooLarge { .. }) => continue,
            Err(error) => return Err(error),
        };
        if let Ok(day) = parse_config(&data, sensor_id, style_id) {
            return Ok(SensorCfg::from_parts(
                candidate_path,
                day.version,
                sensor_id,
                style_id,
                day.modules,
                day.sensor_regs,
            ));
        }
    }
    Err(IspError::NoMatchingConfig(path.to_path_buf()))
}

fn sensor_interface_text(
    result: Result<String, io::Error>,
    path: &Path,
) -> Result<String, IspError> {
    match result {
        Ok(text) => Ok(text),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(String::new()),
        Err(source) => Err(IspError::ConfigIo {
            path: path.to_path_buf(),
            source,
        }),
    }
}

fn read_sensor_id() -> Result<u32, IspError> {
    let text = fs::read_to_string(SENSOR_ID_PATH).map_err(|source| IspError::ConfigIo {
        path: PathBuf::from(SENSOR_ID_PATH),
        source,
    })?;
    parse_sensor_id(&text).ok_or(IspError::InvalidHeaderField {
        field: "sensor_id",
        value: 0,
    })
}

fn read_style_id() -> Result<u8, IspError> {
    match fs::read(STYLE_ID_PATH) {
        Ok(bytes) => Ok(parse_style_id(&bytes)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(0),
        Err(source) => Err(IspError::ConfigIo {
            path: PathBuf::from(STYLE_ID_PATH),
            source,
        }),
    }
}

// The vendor (isp_cfg_file.c:443-453) reads one raw byte with fread; the
// styleId file is binary, not decimal text.
fn parse_style_id(bytes: &[u8]) -> u8 {
    bytes.first().copied().unwrap_or(0)
}

pub(crate) fn parse_sensor_id(text: &str) -> Option<u32> {
    let trimmed = text.trim();
    let digits = trimmed
        .strip_prefix("0x")
        .or_else(|| trimmed.strip_prefix("0X"))
        .unwrap_or(trimmed);
    if digits.is_empty() {
        return None;
    }
    u32::from_str_radix(digits, 16).ok()
}

pub(crate) fn candidate_matches(file_name: &str, sensor_if: &str) -> bool {
    let Some(base) = file_name.strip_suffix(".conf") else {
        return false;
    };
    let valid_name = base
        .strip_prefix("isp_")
        .or_else(|| base.strip_prefix("mipi_1_isp_"))
        .or_else(|| base.strip_prefix("mipi_2_isp_"))
        .is_some_and(|rest| !rest.is_empty());
    if !valid_name {
        return false;
    }
    if sensor_if.contains("mipi1") {
        file_name.contains("mipi_1")
    } else if sensor_if.contains("mipi2") {
        file_name.contains("mipi_2")
    } else {
        !file_name.contains("mipi")
    }
}

fn sorted_candidate_paths(mut candidates: Vec<(String, PathBuf)>) -> Vec<PathBuf> {
    candidates.sort_by(|left, right| left.0.cmp(&right.0));
    candidates.into_iter().map(|(_, path)| path).collect()
}

pub(crate) fn parse_config(
    data: &[u8],
    sensor_id: u32,
    style_id: u8,
) -> Result<DayConfig, IspError> {
    if data.len() > ISP_CFG_MAX_SIZE {
        return Err(IspError::ConfigTooLarge {
            size: data.len(),
            max: ISP_CFG_MAX_SIZE,
        });
    }
    let mut subfiles: Vec<(u8, DayConfig)> = Vec::new();
    let mut offset = 0usize;
    while offset < data.len() && subfiles.len() < MAX_SUBFILES {
        let Some(header_end) = offset.checked_add(HEADER_SIZE) else {
            return Err(IspError::Truncated { offset });
        };
        if header_end > data.len() {
            return Err(IspError::Truncated { offset });
        }
        let header = &data[offset..header_end];
        let version = u32::from_le_bytes([header[0], header[1], header[2], header[3]]);
        if version != 3 && version != 4 {
            return Err(IspError::UnsupportedVersion(version));
        }
        let header_sensor_id = u32::from_le_bytes([header[20], header[21], header[22], header[23]]);
        let year = u16::from_le_bytes([header[24], header[25]]);
        let month = header[26];
        let day = header[27];
        let hour = header[28];
        let minute = header[29];
        let second = header[30];
        let subfile_id = header[31];
        let header_style_id = header[32];
        let subfile_len =
            u32::from_le_bytes([header[36], header[37], header[38], header[39]]) as usize;
        if year < 1900 {
            return Err(IspError::InvalidHeaderField {
                field: "year",
                value: u32::from(year),
            });
        }
        if !(1..=12).contains(&month) {
            return Err(IspError::InvalidHeaderField {
                field: "month",
                value: u32::from(month),
            });
        }
        if !(1..=31).contains(&day) {
            return Err(IspError::InvalidHeaderField {
                field: "day",
                value: u32::from(day),
            });
        }
        if hour > 23 {
            return Err(IspError::InvalidHeaderField {
                field: "hour",
                value: u32::from(hour),
            });
        }
        if minute > 59 {
            return Err(IspError::InvalidHeaderField {
                field: "minute",
                value: u32::from(minute),
            });
        }
        if second > 59 {
            return Err(IspError::InvalidHeaderField {
                field: "second",
                value: u32::from(second),
            });
        }
        if subfile_id > 4 {
            return Err(IspError::InvalidHeaderField {
                field: "subfile_id",
                value: u32::from(subfile_id),
            });
        }
        if header_sensor_id != sensor_id || header_style_id != style_id {
            return Err(IspError::SensorMismatch {
                want_sensor: sensor_id,
                want_style: style_id,
                got_sensor: header_sensor_id,
                got_style: header_style_id,
            });
        }

        let mut pos = header_end;
        let mut modules = Vec::with_capacity(MODULE_COUNT);
        for expected in 0..MODULE_COUNT as u16 {
            let Some(module_end) = pos.checked_add(MODULE_HEADER_SIZE) else {
                return Err(IspError::Truncated { offset: pos });
            };
            if module_end > data.len() {
                return Err(IspError::Truncated { offset: pos });
            }
            let id = u16::from_le_bytes([data[pos], data[pos + 1]]);
            let len = u16::from_le_bytes([data[pos + 2], data[pos + 3]]);
            if id != expected {
                return Err(IspError::UnexpectedModule {
                    expected,
                    actual: id,
                    offset: pos,
                });
            }
            let summary = spec(expected).ok_or(IspError::UnknownModule {
                module_id: expected,
            })?;
            if version == 4 {
                if len != summary.len {
                    return Err(IspError::ModuleLength {
                        module_id: expected,
                        actual: len,
                        expected: summary.len,
                    });
                }
            } else if usize::from(len) < MODULE_HEADER_SIZE || usize::from(len) > MODULE_MAX_SIZE {
                return Err(IspError::InvalidModuleLength {
                    module_id: expected,
                    length: len,
                });
            }
            let Some(end) = pos.checked_add(usize::from(len)) else {
                return Err(IspError::Truncated { offset: pos });
            };
            if end > data.len() {
                return Err(IspError::Truncated { offset: pos });
            }
            modules.push(ModuleBlock {
                id,
                bytes: data[pos..end].to_vec(),
            });
            pos = end;
        }

        let Some(sensor_marker_end) = pos.checked_add(2) else {
            return Err(IspError::Truncated { offset: pos });
        };
        if sensor_marker_end > data.len() {
            return Err(IspError::Truncated { offset: pos });
        }
        let sensor_marker = u16::from_le_bytes([data[pos], data[pos + 1]]);
        if sensor_marker != SENSOR_MODULE_ID {
            return Err(IspError::UnexpectedModule {
                expected: SENSOR_MODULE_ID,
                actual: sensor_marker,
                offset: pos,
            });
        }
        pos = sensor_marker_end;
        let Some(sensor_len_end) = pos.checked_add(2) else {
            return Err(IspError::Truncated { offset: pos });
        };
        if sensor_len_end > data.len() {
            return Err(IspError::Truncated { offset: pos });
        }
        let sensor_len = u16::from_le_bytes([data[pos], data[pos + 1]]);
        let sensor_len_offset = pos;
        pos = sensor_len_end;
        if usize::from(sensor_len) % 4 != 0 {
            return Err(IspError::InvalidSensorBlock {
                length: usize::from(sensor_len),
                offset: sensor_len_offset,
            });
        }
        let Some(sensor_data_end) = pos.checked_add(usize::from(sensor_len)) else {
            return Err(IspError::Truncated { offset: pos });
        };
        if sensor_data_end > data.len() {
            return Err(IspError::Truncated { offset: pos });
        }
        let sensor_regs = data[pos..sensor_data_end].to_vec();
        pos = sensor_data_end;
        let consumed = pos - offset;
        let next_offset = if subfile_len == 0 {
            pos
        } else {
            if subfile_len < consumed {
                return Err(IspError::InvalidSubfileLength {
                    offset,
                    declared: subfile_len,
                    minimum: consumed,
                });
            }
            let Some(end) = offset.checked_add(subfile_len) else {
                return Err(IspError::Truncated { offset });
            };
            if end > data.len() {
                return Err(IspError::Truncated { offset: pos });
            }
            end
        };
        subfiles.push((
            subfile_id,
            DayConfig {
                version,
                modules,
                sensor_regs,
            },
        ));
        offset = next_offset;
    }
    if subfiles.len() < 2 {
        return Err(IspError::TooFewSubfiles {
            count: subfiles.len(),
        });
    }
    for (subfile_id, config) in subfiles {
        if subfile_id == DAY_SUBFILE_ID {
            return Ok(config);
        }
    }
    Err(IspError::MissingDaySubfile)
}

#[cfg(test)]
mod tests;
