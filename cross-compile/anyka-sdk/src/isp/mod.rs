// SPDX-License-Identifier: GPL-3.0-or-later
//! Sensor ISP configuration, module setup, and ISP device session.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use thiserror::Error;

use crate::sys::isp::IspDevice;
pub(crate) use crate::sys::isp::{Isp3dNrRef, IspFlipMirror};

pub(crate) mod config;
pub(crate) mod control;
pub(crate) mod modules;

pub use control::IspEffect;

/// Subfile id of the day-mode configuration in a multi-mode sensor file.
pub(crate) const DAY_SUBFILE_ID: u8 = 0;
/// Subfile id of the night-mode configuration in a multi-mode sensor file.
pub(crate) const NIGHT_SUBFILE_ID: u8 = 1;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ModuleBlock {
    pub(crate) id: u16,
    pub(crate) bytes: Vec<u8>,
}

#[derive(Debug)]
pub(crate) struct SensorCfgInner {
    pub(crate) source: PathBuf,
    pub(crate) sensor_id: u32,
    pub(crate) style_id: u8,
    /// All parsed subfiles keyed by subfile id (0..=4), in file order.
    pub(crate) subfiles: Vec<(u8, config::DayConfig)>,
}

/// Parsed sensor ISP configuration loaded from an `isp_*.conf` file.
///
/// Keeps every parsed subfile keyed by subfile id so day/night switching can
/// reload another mode, while the day subfile remains the default
/// configuration used at startup. Clones share the parsed data cheaply so
/// the configuration can stay alive for the ISP session.
#[derive(Debug, Clone)]
pub struct SensorCfg {
    inner: Arc<SensorCfgInner>,
}

impl SensorCfg {
    pub(crate) fn from_parts(
        source: PathBuf,
        sensor_id: u32,
        style_id: u8,
        subfiles: Vec<(u8, config::DayConfig)>,
    ) -> Self {
        Self {
            inner: Arc::new(SensorCfgInner {
                source,
                sensor_id,
                style_id,
                subfiles,
            }),
        }
    }

    /// Path of the configuration file or directory that was loaded.
    pub fn source(&self) -> &Path {
        &self.inner.source
    }

    /// Sensor ID matched against `/sys/ak_info_dump/sensor_id`.
    pub fn sensor_id(&self) -> u32 {
        self.inner.sensor_id
    }

    /// Raw style ID byte matched against `/etc/jffs2/styleId` (0 if absent).
    pub fn style_id(&self) -> u8 {
        self.inner.style_id
    }

    pub(crate) fn version(&self) -> u32 {
        match self.day() {
            Some(config) => config.version,
            None => 0,
        }
    }

    pub(crate) fn modules(&self) -> &[ModuleBlock] {
        match self.day() {
            Some(config) => &config.modules,
            None => &[],
        }
    }

    pub(crate) fn sensor_regs(&self) -> &[u8] {
        match self.day() {
            Some(config) => &config.sensor_regs,
            None => &[],
        }
    }

    /// Returns one subfile's parsed configuration by subfile id (0..=4).
    ///
    /// The day subfile (0) is the startup configuration; other ids back
    /// day/night mode switching.
    pub(crate) fn subfile(&self, subfile_id: u8) -> Option<&config::DayConfig> {
        self.inner
            .subfiles
            .iter()
            .find(|(id, _)| *id == subfile_id)
            .map(|(_, config)| config)
    }

    fn day(&self) -> Option<&config::DayConfig> {
        self.subfile(DAY_SUBFILE_ID)
    }

    #[cfg(test)]
    pub(crate) fn subfiles_mut(&mut self) -> &mut [(u8, config::DayConfig)] {
        Arc::get_mut(&mut self.inner)
            .expect("unique test config")
            .subfiles
            .as_mut_slice()
    }
}

/// Errors from loading or matching sensor ISP config and starting the ISP.
#[derive(Debug, Error)]
pub enum IspError {
    /// Configuration file or directory could not be accessed.
    #[error("ISP config I/O failed for {path}: {source}")]
    ConfigIo {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    /// Configuration exceeds the 160 KiB limit.
    #[error("ISP config is {size} bytes; limit is {max}")]
    ConfigTooLarge { size: usize, max: usize },
    /// Configuration ended before a header, module, or sensor block.
    #[error("ISP config is truncated at offset {offset}")]
    Truncated { offset: usize },
    /// Header version is neither 3 nor 4.
    #[error("unsupported ISP config version {0}")]
    UnsupportedVersion(u32),
    /// A header timestamp or subfile field is out of range.
    #[error("invalid ISP config header field {field}: {value}")]
    InvalidHeaderField { field: &'static str, value: u32 },
    /// Header sensor or style does not match the camera.
    #[error(
        "ISP config sensor/style mismatch: want sensor {want_sensor:#x} style {want_style}, got sensor {got_sensor:#x} style {got_style}"
    )]
    SensorMismatch {
        want_sensor: u32,
        want_style: u8,
        got_sensor: u32,
        got_style: u8,
    },
    /// Module ID at the expected position differs from the table.
    #[error("ISP config module expected {expected} at offset {offset}, found {actual}")]
    UnexpectedModule {
        expected: u16,
        actual: u16,
        offset: usize,
    },
    /// v4 module length differs from the module table.
    #[error("ISP config module {module_id} has length {actual}, expected {expected}")]
    ModuleLength {
        module_id: u16,
        actual: u16,
        expected: u16,
    },
    /// v3 module length is below the header or above the size limit.
    #[error("ISP config module {module_id} has invalid length {length}")]
    InvalidModuleLength { module_id: u16, length: u16 },
    /// A module write slice falls outside the module data.
    #[error("ISP config module {module_id} at offset {offset} does not fit")]
    ModuleOutOfBounds { module_id: u16, offset: usize },
    /// Module ID is not present in the module table.
    #[error("unknown ISP module {module_id}")]
    UnknownModule { module_id: u16 },
    /// Sensor register block length is invalid.
    #[error("ISP sensor block at offset {offset} has invalid length {length}")]
    InvalidSensorBlock { length: usize, offset: usize },
    /// No day-mode (subfile id 0) configuration was found.
    #[error("ISP config has no day-mode subfile")]
    MissingDaySubfile,
    /// The file contains fewer than two subfiles.
    #[error("ISP config has fewer than two subfiles ({count})")]
    TooFewSubfiles { count: usize },
    /// Declared subfile length is smaller than the parsed contents.
    #[error(
        "ISP config subfile at offset {offset} declares length {declared}, but its contents need {minimum}"
    )]
    InvalidSubfileLength {
        offset: usize,
        declared: usize,
        minimum: usize,
    },
    /// No suitable configuration file was found in the directory.
    #[error("no matching ISP config file in {0}")]
    NoMatchingConfig(PathBuf),
    /// `/dev/isp_char` could not be opened.
    #[error("ISP device open failed for {path}: {source}")]
    DeviceOpen {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    /// An ISP device ioctl failed.
    #[error("ISP ioctl {operation} failed: {source}")]
    Ioctl {
        operation: &'static str,
        #[source]
        source: io::Error,
    },
    /// A control request failed SDK-side policy validation.
    #[error("ISP control rejected: {0}")]
    ControlRejected(&'static str),
    /// The configuration has no subfile with the requested id.
    #[error("ISP config has no subfile {subfile_id}")]
    MissingSubfile { subfile_id: u8 },
}

/// Non-fatal ISP module write failure recorded during startup.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IspDiagnostic {
    /// Module whose write failed.
    pub module_id: u16,
    /// Vendor ISP ioctl command that failed.
    pub command: u32,
    /// OS errno returned by the failed ioctl.
    pub errno: i32,
}

pub(crate) trait IspPort: Send {
    fn write_module(&mut self, command: u32, payload: &[u8]) -> io::Result<()>;
    fn load_sensor(&mut self, registers: &[u8]) -> io::Result<()>;
    fn set_3d_nr_ref(&mut self, attr: &Isp3dNrRef) -> io::Result<()>;
    fn set_flip_mirror(&mut self, info: &IspFlipMirror) -> io::Result<()>;
    /// Reads an ISP attribute payload; `out` must be the driver struct's size.
    fn isp_ioctl_read(&mut self, command: u32, out: &mut [u8]) -> io::Result<()>;
    /// Writes an ISP attribute payload to an attribute ioctl.
    fn isp_ioctl_write(&mut self, command: u32, data: &[u8]) -> io::Result<()>;
}

impl IspPort for IspDevice {
    fn write_module(&mut self, command: u32, payload: &[u8]) -> io::Result<()> {
        IspDevice::write_module(self, command, payload)
    }

    fn load_sensor(&mut self, registers: &[u8]) -> io::Result<()> {
        IspDevice::load_sensor(self, registers)
    }

    fn set_3d_nr_ref(&mut self, attr: &Isp3dNrRef) -> io::Result<()> {
        IspDevice::set_3d_nr_ref(self, attr)
    }

    fn set_flip_mirror(&mut self, info: &IspFlipMirror) -> io::Result<()> {
        IspDevice::set_flip_mirror(self, info)
    }

    fn isp_ioctl_read(&mut self, command: u32, out: &mut [u8]) -> io::Result<()> {
        IspDevice::ioctl_read(self, command, out)
    }

    fn isp_ioctl_write(&mut self, command: u32, data: &[u8]) -> io::Result<()> {
        IspDevice::ioctl_write(self, command, data)
    }
}

pub(crate) struct IspSession {
    port: Box<dyn IspPort>,
    device: Option<IspDevice>,
    cfg: SensorCfg,
    control: control::ControlState,
}

impl IspSession {
    pub(crate) fn open(cfg: &SensorCfg) -> Result<(Self, Vec<IspDiagnostic>), IspError> {
        let device = IspDevice::open().map_err(|source| IspError::DeviceOpen {
            path: PathBuf::from("/dev/isp_char"),
            source,
        })?;
        let handle = device.clone();
        let (mut session, diagnostics) = start(cfg, Box::new(device))?;
        session.device = Some(handle);
        Ok((session, diagnostics))
    }

    pub(crate) fn user_param_device(&self) -> Option<IspDevice> {
        self.device.clone()
    }

    pub(crate) fn set_3d_nr_ref(&mut self, attr: &Isp3dNrRef) -> Result<(), IspError> {
        self.port
            .set_3d_nr_ref(attr)
            .map_err(|source| IspError::Ioctl {
                operation: "AK_ISP_SET_3D_NR_REF",
                source,
            })
    }

    pub(crate) fn set_flip_mirror(&mut self, flip: bool, mirror: bool) -> Result<(), IspError> {
        let info = IspFlipMirror {
            flip_en: i32::from(flip),
            mirror_en: i32::from(mirror),
        };
        self.port
            .set_flip_mirror(&info)
            .map_err(|source| IspError::Ioctl {
                operation: "AK_ISP_SET_FLIP_MIRROR",
                source,
            })
    }

    pub(crate) fn set_isp_effect(&mut self, effect: IspEffect, value: i32) -> Result<(), IspError> {
        control::set_effect(&mut self.control, &mut *self.port, effect, value)
    }

    pub(crate) fn set_day_night_mode(&mut self, night: bool) -> Result<(), IspError> {
        control::switch_mode(&mut self.control, &mut *self.port, &self.cfg, night)
    }

    pub(crate) fn set_isp_blc(&mut self, level: i32) -> Result<(), IspError> {
        control::set_blc(&mut self.control, &mut *self.port, level)
    }

    pub(crate) fn get_isp_blc(&mut self) -> Result<Vec<u8>, IspError> {
        control::get_blc(&mut *self.port)
    }

    pub(crate) fn set_isp_wb_type(&mut self, wb_type: u16) -> Result<(), IspError> {
        control::set_wb_type(&mut *self.port, wb_type)
    }

    pub(crate) fn set_isp_mwb_gains(&mut self, r_gain: u16, b_gain: u16) -> Result<(), IspError> {
        control::set_mwb_gains(&mut *self.port, r_gain, b_gain)
    }

    pub(crate) fn get_isp_mwb(&mut self) -> Result<Vec<u8>, IspError> {
        control::get_mwb(&mut *self.port)
    }

    pub(crate) fn set_isp_power_hz(&mut self, hz: i32) -> Result<(), IspError> {
        control::set_power_hz(&mut self.control, &mut *self.port, hz)
    }

    pub(crate) fn isp_ae_luma(&mut self) -> Result<u8, IspError> {
        control::ae_luma(&mut *self.port)
    }

    pub(crate) fn isp_lum_factor(&mut self) -> Result<i32, IspError> {
        control::lum_factor(&mut *self.port)
    }

    pub(crate) fn isp_ae_attr(&mut self) -> Result<Vec<u8>, IspError> {
        control::ae_attr(&mut *self.port)
    }

    pub(crate) fn isp_awb_stat(&mut self) -> Result<[i32; 10], IspError> {
        control::awb_stat(&mut *self.port)
    }

    pub(crate) fn isp_ae_run_info(&mut self) -> Result<Vec<u8>, IspError> {
        control::ae_run_info(&mut *self.port)
    }
}

pub(crate) fn start(
    cfg: &SensorCfg,
    mut port: Box<dyn IspPort>,
) -> Result<(IspSession, Vec<IspDiagnostic>), IspError> {
    let mut diagnostics = Vec::new();
    let mut control = control::ControlState::new();
    for module in cfg.modules() {
        let summary = modules::spec(module.id).ok_or(IspError::UnknownModule {
            module_id: module.id,
        })?;
        let normalized =
            modules::normalize_module(module.id, &module.bytes, cfg.version(), summary)?;
        for write in summary.writes {
            let begin = usize::from(write.offset);
            let end =
                begin
                    .checked_add(usize::from(write.len))
                    .ok_or(IspError::ModuleOutOfBounds {
                        module_id: module.id,
                        offset: begin,
                    })?;
            let payload = normalized
                .get(begin..end)
                .ok_or(IspError::ModuleOutOfBounds {
                    module_id: module.id,
                    offset: begin,
                })?;
            if let Err(error) = port.write_module(write.command, payload) {
                diagnostics.push(IspDiagnostic {
                    module_id: module.id,
                    command: write.command,
                    errno: error.raw_os_error().unwrap_or(0),
                });
            }
        }
        control::note_module(&mut control, module.id, module.bytes.len(), &normalized);
    }
    port.load_sensor(cfg.sensor_regs())
        .map_err(|source| IspError::Ioctl {
            operation: "AK_ISP_INIT_SENSOR_DEV",
            source,
        })?;
    // The vendor memsets its anti-flicker cache at the end of module init, so
    // a fresh startup always recomputes the power-line exposure step.
    control::clear_anti_flicker(&mut control);
    // Match vendor isp_fps_main/init_fps_info at VI startup: the sensor starts
    // at the profile's high frame rate rather than the previous sensor state.
    control::init_fps(&mut *port)?;
    Ok((
        IspSession {
            port,
            device: None,
            cfg: cfg.clone(),
            control,
        },
        diagnostics,
    ))
}

#[cfg(test)]
pub(crate) fn fixture_cfg(version: u32) -> SensorCfg {
    let modules = modules::MODULE_SPECS
        .iter()
        .map(|summary| {
            let mut bytes = vec![(summary.id as u8).wrapping_add(1); usize::from(summary.len)];
            bytes[0..2].copy_from_slice(&summary.id.to_le_bytes());
            bytes[2..4].copy_from_slice(&summary.len.to_le_bytes());
            ModuleBlock {
                id: summary.id,
                bytes,
            }
        })
        .collect();
    SensorCfg::from_parts(
        PathBuf::from("/test/isp.conf"),
        0x1084,
        0,
        vec![(
            DAY_SUBFILE_ID,
            config::DayConfig {
                version,
                modules,
                sensor_regs: vec![0x11; 32],
            },
        )],
    )
}

#[cfg(test)]
mod tests;
