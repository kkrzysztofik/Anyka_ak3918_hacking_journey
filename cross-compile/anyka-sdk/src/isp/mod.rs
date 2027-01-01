// SPDX-License-Identifier: GPL-3.0-or-later
//! Sensor ISP configuration, module setup, and ISP device session.

use std::io;
use std::path::PathBuf;

use thiserror::Error;

pub(crate) mod modules;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ModuleBlock {
    pub(crate) id: u16,
    pub(crate) bytes: Vec<u8>,
}

#[derive(Debug, Error)]
pub enum IspError {
    #[error("ISP config I/O failed for {path}: {source}")]
    ConfigIo {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("ISP config is {size} bytes; limit is {max}")]
    ConfigTooLarge { size: usize, max: usize },
    #[error("ISP config is truncated at offset {offset}")]
    Truncated { offset: usize },
    #[error("unsupported ISP config version {0}")]
    UnsupportedVersion(u32),
    #[error("invalid ISP config header field {field}: {value}")]
    InvalidHeaderField {
        field: &'static str,
        value: u32,
    },
    #[error(
        "ISP config sensor/style mismatch: want sensor {want_sensor:#x} style {want_style}, got sensor {got_sensor:#x} style {got_style}"
    )]
    SensorMismatch {
        want_sensor: u32,
        want_style: u8,
        got_sensor: u32,
        got_style: u8,
    },
    #[error("ISP config module expected {expected} at offset {offset}, found {actual}")]
    UnexpectedModule {
        expected: u16,
        actual: u16,
        offset: usize,
    },
    #[error("ISP config module {module_id} has length {actual}, expected {expected}")]
    ModuleLength {
        module_id: u16,
        actual: u16,
        expected: u16,
    },
    #[error("ISP config module {module_id} has invalid length {length}")]
    InvalidModuleLength { module_id: u16, length: u16 },
    #[error("ISP config module {module_id} at offset {offset} does not fit")]
    ModuleOutOfBounds { module_id: u16, offset: usize },
    #[error("unknown ISP module {module_id}")]
    UnknownModule { module_id: u16 },
    #[error("ISP sensor block at offset {offset} has invalid length {length}")]
    InvalidSensorBlock { length: usize, offset: usize },
    #[error("ISP config has no day-mode subfile")]
    MissingDaySubfile,
    #[error("ISP config has fewer than two subfiles ({count})")]
    TooFewSubfiles { count: usize },
    #[error("no matching ISP config file in {0}")]
    NoMatchingConfig(PathBuf),
    #[error("ISP device open failed for {path}: {source}")]
    DeviceOpen {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("ISP ioctl {operation} failed: {source}")]
    Ioctl {
        operation: &'static str,
        #[source]
        source: io::Error,
    },
}
