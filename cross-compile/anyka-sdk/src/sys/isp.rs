// SPDX-License-Identifier: GPL-3.0-or-later
//! `/dev/isp_char` fd and raw ISP ioctl wrappers.

use std::ffi::c_void;
use std::fs::{File, OpenOptions};
use std::io;
use std::os::fd::AsRawFd;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::sync::Arc;

const ISP_DEVICE: &str = "/dev/isp_char";

pub(crate) const AK_ISP_SET_3D_NR_REF: u32 = 0x4004_4967;
pub(crate) const AK_ISP_INIT_SENSOR_DEV: u32 = 0x4004_4969;
pub(crate) const AK_ISP_SET_USER_PARAMS: u32 = 0x4004_496d;
pub(crate) const AK_ISP_SET_FLIP_MIRROR: u32 = 0x4004_4979;
pub(crate) const AK_ISP_USER_CID_SET_OSD_COLOR_TABLE_ATTR: u32 = 0x4005_490a;
pub(crate) const AK_ISP_USER_CID_SET_MAIN_CHANNEL_OSD_CONTEXT_ATTR: u32 = 0x4005_490b;
pub(crate) const AK_ISP_USER_CID_SET_SUB_CHANNEL_OSD_CONTEXT_ATTR: u32 = 0x4005_490c;
pub(crate) const AK_ISP_USER_CID_SET_MAIN_CHANNEL_OSD_MEM_ATTR: u32 = 0x4005_490d;
pub(crate) const AK_ISP_USER_CID_SET_SUB_CHANNEL_OSD_MEM_ATTR: u32 = 0x4005_490e;

/// OSD user-parameter payload: a command id plus the 128 data bytes the
/// Anyka ISP driver reads (132 bytes total, matching the vendor ABI).
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct IspUserParam {
    pub(crate) id: u32,
    pub(crate) data: [u8; 128],
}

impl Default for IspUserParam {
    fn default() -> Self {
        Self {
            id: 0,
            data: [0; 128],
        }
    }
}

/// Flip/mirror request matching the C `isp_flip_mirror_info`: two 32-bit
/// enables written by `AK_ISP_SET_FLIP_MIRROR`.
#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct IspFlipMirror {
    pub(crate) flip_en: i32,
    pub(crate) mirror_en: i32,
}

#[allow(dead_code)]
#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Isp3dNrRef {
    pub(crate) y_addr: u32,
    pub(crate) y_size: u32,
    pub(crate) u_addr: u32,
    pub(crate) u_size: u32,
    pub(crate) v_addr: u32,
    pub(crate) v_size: u32,
}

#[allow(dead_code)]
#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
struct SensorInitPara {
    num: u16,
    _pad: u16,
    reg_info: u32,
}

/// Shared `/dev/isp_char` handle.
///
/// Clones refer to the same open file description, so OSD and VI share one
/// ISP session instead of opening the device twice. The vendor OSD path runs
/// on the VI handle's ISP session for the same reason.
#[derive(Clone)]
pub(crate) struct IspDevice {
    file: Arc<File>,
}

impl IspDevice {
    pub(crate) fn open() -> io::Result<Self> {
        Self::open_path(Path::new(ISP_DEVICE))
    }

    pub(crate) fn open_path(path: &Path) -> io::Result<Self> {
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .custom_flags(libc::O_CLOEXEC)
            .open(path)?;
        Ok(Self {
            file: Arc::new(file),
        })
    }

    fn ioctl_raw(&self, command: u32, argument: *mut c_void) -> io::Result<()> {
        loop {
            // SAFETY: the caller passes the argument layout required by the
            // Anyka ISP ioctl, and the descriptor is live for the lifetime of self.
            let result =
                unsafe { libc::ioctl(self.file.as_raw_fd(), command as libc::c_ulong, argument) };
            if result >= 0 {
                return Ok(());
            }
            let error = io::Error::last_os_error();
            if error.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(error);
        }
    }

    pub(crate) fn write_module(&self, command: u32, payload: &[u8]) -> io::Result<()> {
        self.ioctl_raw(command, payload.as_ptr() as *mut c_void)
    }

    pub(crate) fn load_sensor(&self, registers: &[u8]) -> io::Result<()> {
        if !registers.len().is_multiple_of(4) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "sensor register block is not a multiple of 4 bytes",
            ));
        }
        let pointer = u32::try_from(registers.as_ptr() as usize).map_err(|_| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "sensor register pointer does not fit in 32 bits",
            )
        })?;
        let num = u16::try_from(registers.len() / 4).map_err(|_| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "sensor register count exceeds 65535",
            )
        })?;
        let mut params = SensorInitPara {
            num,
            _pad: 0,
            reg_info: pointer,
        };
        self.ioctl_raw(
            AK_ISP_INIT_SENSOR_DEV,
            &mut params as *mut SensorInitPara as *mut c_void,
        )
    }

    pub(crate) fn set_3d_nr_ref(&self, attr: &Isp3dNrRef) -> io::Result<()> {
        self.ioctl_raw(
            AK_ISP_SET_3D_NR_REF,
            attr as *const Isp3dNrRef as *mut c_void,
        )
    }

    pub(crate) fn set_flip_mirror(&self, info: &IspFlipMirror) -> io::Result<()> {
        self.ioctl_raw(
            AK_ISP_SET_FLIP_MIRROR,
            info as *const IspFlipMirror as *mut c_void,
        )
    }

    pub(crate) fn set_user_param(&self, param: &IspUserParam) -> io::Result<()> {
        self.ioctl_raw(
            AK_ISP_SET_USER_PARAMS,
            param as *const IspUserParam as *mut c_void,
        )
    }
}

#[cfg(test)]
mod tests;
