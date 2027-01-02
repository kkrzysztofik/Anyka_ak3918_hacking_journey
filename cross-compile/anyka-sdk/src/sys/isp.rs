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
// The MISC module write is reached through MODULE_SPECS; this named copy
// is the vendor-header reference the control tests assert against.
#[allow(dead_code)]
pub(crate) const AK_ISP_SET_MISC_ATTR: u32 = 0x4004_496e;

// Daemon-facing ISP control commands, transcribed from
// cross-compile/vendor-daemon/include/ak_isp_char.h (magic 'I').
pub(crate) const AK_ISP_VP_GET_BLC: u32 = 0x8004_4901;
pub(crate) const AK_ISP_VP_SET_BLC: u32 = 0x4004_4902;
pub(crate) const AK_ISP_GET_WDR: u32 = 0x8004_491c;
pub(crate) const AK_ISP_SET_WDR: u32 = 0x4004_491b;
pub(crate) const AK_ISP_GET_SHARP: u32 = 0x8004_4926;
pub(crate) const AK_ISP_SET_SHARP: u32 = 0x4004_4925;
pub(crate) const AK_ISP_SET_YUV_EFFECT: u32 = 0x4004_4941;
pub(crate) const AK_ISP_GET_YUV_EFFECT: u32 = 0x8004_4942;
pub(crate) const AK_ISP_GET_FRAME_RATE: u32 = 0x8004_494f;
pub(crate) const AK_ISP_SET_AE: u32 = 0x4004_4950;
pub(crate) const AK_ISP_GET_AE: u32 = 0x8004_4951;
pub(crate) const AK_ISP_GET_AE_RUN_INFO: u32 = 0x8004_4952;
pub(crate) const AK_ISP_SET_WB_TYPE: u32 = 0x4004_4953;
// Read-back counterpart of AK_ISP_SET_WB_TYPE; the SDK surface does not
// expose a WB-type getter yet, so no lib caller exists (value is pinned
// by the sys/isp tests).
#[allow(dead_code)]
pub(crate) const AK_ISP_GET_WB_TYPE: u32 = 0x8004_4954;
pub(crate) const AK_ISP_GET_AWB_STAT_INFO: u32 = 0x8004_4959;
pub(crate) const AK_ISP_SET_MWB: u32 = 0x4004_4963;
pub(crate) const AK_ISP_GET_MWB: u32 = 0x8004_4964;
pub(crate) const AK_ISP_SET_SENSOR_FPS: u32 = 0x4004_497a;
pub(crate) const AK_ISP_GET_SENSOR_FPS: u32 = 0x8004_497b;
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

/// Black-level correction attribute (vendor `AK_ISP_BLC`, 18 bytes).
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) struct IspBlc {
    pub(crate) black_level_enable: u16,
    pub(crate) bl_r_a: u16,
    pub(crate) bl_gr_a: u16,
    pub(crate) bl_gb_a: u16,
    pub(crate) bl_b_a: u16,
    pub(crate) bl_r_offset: i16,
    pub(crate) bl_gr_offset: i16,
    pub(crate) bl_gb_offset: i16,
    pub(crate) bl_b_offset: i16,
}

/// Black-level attribute wrapper: mode flag, manual block, nine linkage
/// blocks (vendor `AK_ISP_BLC_ATTR`, 182 bytes).
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) struct IspBlcAttr {
    pub(crate) blc_mode: u16,
    pub(crate) m_blc: IspBlc,
    pub(crate) linkage_blc: [IspBlc; 9],
}

/// Manual white-balance gains and offsets (vendor `AK_ISP_MWB_ATTR`, 12 bytes).
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) struct IspMwbAttr {
    pub(crate) r_gain: u16,
    pub(crate) g_gain: u16,
    pub(crate) b_gain: u16,
    pub(crate) r_offset: i16,
    pub(crate) g_offset: i16,
    pub(crate) b_offset: i16,
}

/// White-balance type selector (vendor `AK_ISP_WB_TYPE_ATTR`, 2 bytes).
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) struct IspWbType {
    pub(crate) wb_type: u16,
}

/// YUV effect attributes: luma and chroma gain/offset pair plus dark margin
/// enable (vendor `AK_ISP_EFFECT_ATTR`, 10 bytes).
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) struct IspEffectAttr {
    pub(crate) y_a: u16,
    pub(crate) y_b: i16,
    pub(crate) uv_a: i16,
    pub(crate) uv_b: i16,
    pub(crate) dark_margin_en: u16,
}

/// Auto-exposure attributes (vendor `AK_ISP_AE_ATTR`, 204 bytes).
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) struct IspAeAttr {
    pub(crate) exp_time_max: u32,
    pub(crate) exp_time_min: u32,
    pub(crate) d_gain_max: u32,
    pub(crate) d_gain_min: u32,
    pub(crate) isp_d_gain_min: u32,
    pub(crate) isp_d_gain_max: u32,
    pub(crate) a_gain_max: u32,
    pub(crate) a_gain_min: u32,
    pub(crate) exp_step: u32,
    pub(crate) exp_stable_range: u32,
    pub(crate) target_lumiance: u32,
    pub(crate) envi_gain_range: [[u32; 2]; 10],
    pub(crate) hist_weight: [u32; 16],
    pub(crate) oe_suppress_en: u32,
    pub(crate) oe_detect_scope: u32,
    pub(crate) oe_rate_max: u32,
    pub(crate) oe_rate_min: u32,
}

/// Live AE statistics (vendor `AK_ISP_AE_RUN_INFO`, 36 bytes). The vendor
/// struct carries one implicit padding byte after `current_darked_flag`.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) struct IspAeRunInfo {
    pub(crate) avg_lumi: u8,
    pub(crate) avg_comp: u8,
    pub(crate) darked: u8,
    pub(crate) _pad: u8,
    pub(crate) a_gain: i32,
    pub(crate) d_gain: i32,
    pub(crate) isp_d_gain: i32,
    pub(crate) exp_time: i32,
    pub(crate) a_gain_step: u32,
    pub(crate) d_gain_step: u32,
    pub(crate) isp_d_gain_step: u32,
    pub(crate) exp_time_step: u32,
}

/// Frame-rate control attribute (vendor `AK_ISP_FRAME_RATE_ATTR`, 24 bytes).
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) struct IspFrameRateAttr {
    pub(crate) hight_light_frame_rate: u32,
    pub(crate) hight_light_max_exp_time: u32,
    pub(crate) hight_light_to_low_light_gain: u32,
    pub(crate) low_light_frame_rate: u32,
    pub(crate) low_light_max_exp_time: u32,
    pub(crate) low_light_to_hight_light_gain: u32,
}

/// Reinterpret an exact-size driver attribute payload as a `repr(C)` struct.
///
/// The payload length must match `size_of::<T>()`; these structs contain only
/// integers with alignment 4 or less, so unaligned reads are always valid.
pub(crate) fn attr_from_bytes<T: Copy>(bytes: &[u8]) -> io::Result<T> {
    if bytes.len() != std::mem::size_of::<T>() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "ISP attribute payload has the wrong size",
        ));
    }
    // SAFETY: the payload is exactly size_of::<T>() bytes, T: Copy, and any
    // bit pattern is a valid value for these integer-only repr(C) structs.
    Ok(unsafe { std::ptr::read_unaligned(bytes.as_ptr().cast::<T>()) })
}

/// Serialize a `repr(C)` attribute struct into its driver payload bytes.
pub(crate) fn attr_to_bytes<T: Copy>(value: &T) -> Vec<u8> {
    let mut bytes = vec![0u8; std::mem::size_of::<T>()];
    // SAFETY: `bytes` has exactly size_of::<T>() elements and T: Copy, so the
    // struct can be copied byte-for-byte into the buffer unaligned.
    unsafe { std::ptr::write_unaligned(bytes.as_mut_ptr().cast::<T>(), *value) };
    bytes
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

    /// Raw read: fills `out` from an ISP attribute ioctl. The caller sizes the
    /// buffer to the driver's attribute struct.
    pub(crate) fn ioctl_read(&self, command: u32, out: &mut [u8]) -> io::Result<()> {
        self.ioctl_raw(command, out.as_mut_ptr() as *mut c_void)
    }

    /// Raw write: passes an ISP attribute payload to an attribute ioctl.
    pub(crate) fn ioctl_write(&self, command: u32, data: &[u8]) -> io::Result<()> {
        self.ioctl_raw(command, data.as_ptr() as *mut c_void)
    }
}

#[cfg(test)]
mod tests;
