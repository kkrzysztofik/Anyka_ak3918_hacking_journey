// SPDX-License-Identifier: GPL-3.0-or-later
//! Raw `/dev/akpcm_cdev*` PCM ioctl ABI.
//!
//! This module is the only place in the crate where `unsafe` appears for the
//! PCM paths: the ioctl numbers, the `akpcm_pars`/`akpcm_features` layouts,
//! and the buffer types mirror the vendor `include_inner/akpcm.h` on 32-bit
//! ARM. Everything above talks to the device through the [`PcmPort`] seam.
// The `Ai`/`Ao` consumers land in the following tasks; drop this allow once
// every item below has a caller.
#![allow(dead_code)]

use std::fs::{File, OpenOptions};
use std::io;
use std::os::fd::AsRawFd;
use std::os::unix::fs::OpenOptionsExt;

/// AI capture device node (hardware ADC).
pub(crate) const AI_DEVICE: &str = "/dev/akpcm_cdev1";
/// AO playback device node (DAC).
pub(crate) const AO_DEVICE: &str = "/dev/akpcm_cdev0";

// ioctl numbers computed with the vendored ARM compiler from akpcm.h.
pub(crate) const IOC_PREPARE: u32 = 0x0000_50E0;
pub(crate) const IOC_RESUME: u32 = 0x0000_50E1;
pub(crate) const IOC_PAUSE: u32 = 0x0000_50E2;
pub(crate) const IOC_RSTBUF: u32 = 0x0000_50E3;
pub(crate) const IOC_NOTICE_END: u32 = 0x0000_50E9;
pub(crate) const IOC_GETTIMER: u32 = 0x8004_50E6;
pub(crate) const IOC_GET_STATUS: u32 = 0x8004_50E7;
pub(crate) const IOC_GET_DATA_LENGTH: u32 = 0x8004_50E8;
pub(crate) const IOC_GET_FEATS: u32 = 0x8040_50F0;
pub(crate) const IOC_SET_PARS: u32 = 0x401C_50F2;
pub(crate) const IOC_SET_SOURCES: u32 = 0x4004_5010;
pub(crate) const IOC_SET_GAIN: u32 = 0x4004_5030;
pub(crate) const IOC_SET_DEV: u32 = 0x4004_5070;
pub(crate) const IOC_SET_SPEAKER: u32 = 0x4004_5081;

/// `struct akpcm_pars` (28 bytes on 32-bit ARM).
#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct PcmParams {
    pub(crate) rate: u32,
    pub(crate) channels: u32,
    pub(crate) sample_bits: u32,
    pub(crate) period_bytes: u32,
    pub(crate) periods: u32,
    pub(crate) threshold: u32,
    pub(crate) reserved: u32,
}

/// `struct akpcm_features` (16 `u32` fields, 64 bytes).
#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct PcmFeatures {
    pub(crate) rates: u32,
    pub(crate) actual_rate: u32,
    pub(crate) rate_min: u32,
    pub(crate) rate_max: u32,
    pub(crate) sample_bits: u32,
    pub(crate) channels_min: u32,
    pub(crate) channels_max: u32,
    pub(crate) period_bytes_min: u32,
    pub(crate) period_bytes_max: u32,
    pub(crate) periods_min: u32,
    pub(crate) periods_max: u32,
    pub(crate) hp_gain_max: u32,
    pub(crate) li_gain_max: u32,
    pub(crate) mic_gain_max: u32,
    pub(crate) play_dev: u32,
    pub(crate) cptr_dev: u32,
}

/// How a device node is opened.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PcmAccess {
    /// Open read-only (AI capture).
    Read,
    /// Open write-only (AO playback).
    Write,
}

/// An open `/dev/akpcm_cdev*` device node.
pub(crate) struct DevPcm {
    file: File,
}

impl DevPcm {
    /// Open a PCM device node read-only or write-only.
    pub(crate) fn open(path: &str, access: PcmAccess) -> io::Result<Self> {
        let file = OpenOptions::new()
            .read(matches!(access, PcmAccess::Read))
            .write(matches!(access, PcmAccess::Write))
            .custom_flags(libc::O_CLOEXEC)
            .open(path)?;
        Ok(Self { file })
    }

    /// Issue one ioctl, retrying `EINTR`.
    fn ioctl(&self, request: u32, argument: *mut core::ffi::c_void) -> io::Result<()> {
        loop {
            // SAFETY: `self.file` holds a live device fd for the lifetime of
            // `self`, `request` is a kernel-validated PCM ioctl number, and
            // `argument` is either null or a pointer to a live local value or
            // caller buffer whose layout matches the akpcm ABI.
            let result = unsafe {
                libc::ioctl(
                    self.file.as_raw_fd(),
                    request as libc::c_ulong,
                    argument,
                )
            };
            if result >= 0 {
                return Ok(());
            }
            let source = io::Error::last_os_error();
            if source.raw_os_error() == Some(libc::EINTR) {
                continue;
            }
            return Err(source);
        }
    }
}

/// Safe ioctl/read/write seam over one PCM device.
pub(crate) trait PcmPort: Send {
    /// Pause capture or playback.
    fn pause(&mut self) -> io::Result<()>;
    /// Prepare the device with the configured parameters.
    fn prepare(&mut self) -> io::Result<()>;
    /// Reset the driver buffers.
    fn reset(&mut self) -> io::Result<()>;
    /// Announce the end of a stream.
    fn notice_end(&mut self) -> io::Result<()>;
    /// Resume; `Some(flags)` passes an `int` flags word (AI), `None` NULL (AO).
    fn resume(&mut self, flags: Option<i32>) -> io::Result<()>;
    /// Apply `akpcm_pars` parameters.
    fn set_params(&mut self, params: &PcmParams) -> io::Result<()>;
    /// Read `akpcm_features`.
    fn get_features(&mut self) -> io::Result<PcmFeatures>;
    /// Set the signal source mask.
    fn set_sources(&mut self, source: i32) -> io::Result<()>;
    /// Set the gain (headphone/mic driver gain).
    fn set_gain(&mut self, gain: i32) -> io::Result<()>;
    /// Set the capture/play device selection.
    fn set_device(&mut self, device: i32) -> io::Result<()>;
    /// Enable or disable the speaker path.
    fn set_speaker(&mut self, enable: bool) -> io::Result<()>;
    /// Bytes of PCM data queued in the driver.
    fn data_length(&mut self) -> io::Result<u64>;
    /// Device timer in milliseconds.
    fn timer(&mut self) -> io::Result<u64>;
    /// Driver status; nonzero means actively playing/capturing.
    fn status(&mut self) -> io::Result<i32>;
    /// Read PCM bytes; returns the count, including 0.
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize>;
    /// Write PCM bytes; returns the count, including 0.
    fn write(&mut self, buf: &[u8]) -> io::Result<usize>;
}

impl PcmPort for DevPcm {
    fn pause(&mut self) -> io::Result<()> {
        self.ioctl(IOC_PAUSE, core::ptr::null_mut())
    }

    fn prepare(&mut self) -> io::Result<()> {
        self.ioctl(IOC_PREPARE, core::ptr::null_mut())
    }

    fn reset(&mut self) -> io::Result<()> {
        // The vendor AO passes NULL and the AI a dummy pointer; NULL is the
        // safe reset request for both devices.
        self.ioctl(IOC_RSTBUF, core::ptr::null_mut())
    }

    fn notice_end(&mut self) -> io::Result<()> {
        self.ioctl(IOC_NOTICE_END, core::ptr::null_mut())
    }

    fn resume(&mut self, flags: Option<i32>) -> io::Result<()> {
        match flags {
            Some(flags) => {
                let mut flags = flags;
                // SAFETY: `flags` is a live local `i32`; the driver reads one
                // `int` flags word from the pointer for the duration of the
                // synchronous ioctl.
                self.ioctl(IOC_RESUME, core::ptr::addr_of_mut!(flags).cast())
            }
            None => self.ioctl(IOC_RESUME, core::ptr::null_mut()),
        }
    }

    fn set_params(&mut self, params: &PcmParams) -> io::Result<()> {
        // SAFETY: `params` outlives the synchronous ioctl and its `repr(C)`
        // layout matches the driver's 28-byte `akpcm_pars`.
        self.ioctl(
            IOC_SET_PARS,
            params as *const PcmParams as *mut core::ffi::c_void,
        )
    }

    fn get_features(&mut self) -> io::Result<PcmFeatures> {
        let mut features = PcmFeatures::default();
        // SAFETY: `features` is a live local 64-byte buffer matching the
        // driver's `akpcm_features` layout.
        self.ioctl(IOC_GET_FEATS, core::ptr::addr_of_mut!(features).cast())?;
        Ok(features)
    }

    fn set_sources(&mut self, source: i32) -> io::Result<()> {
        let mut source = source;
        // SAFETY: `source` is a live local `int` matching the ioctl ABI.
        self.ioctl(IOC_SET_SOURCES, core::ptr::addr_of_mut!(source).cast())
    }

    fn set_gain(&mut self, gain: i32) -> io::Result<()> {
        let mut gain = gain;
        // SAFETY: `gain` is a live local `int` matching the ioctl ABI.
        self.ioctl(IOC_SET_GAIN, core::ptr::addr_of_mut!(gain).cast())
    }

    fn set_device(&mut self, device: i32) -> io::Result<()> {
        let mut device = device;
        // SAFETY: `device` is a live local `int` matching the ioctl ABI.
        self.ioctl(IOC_SET_DEV, core::ptr::addr_of_mut!(device).cast())
    }

    fn set_speaker(&mut self, enable: bool) -> io::Result<()> {
        let mut value = i32::from(enable);
        // SAFETY: `value` is a live local `int` matching the ioctl ABI.
        self.ioctl(IOC_SET_SPEAKER, core::ptr::addr_of_mut!(value).cast())
    }

    fn data_length(&mut self) -> io::Result<u64> {
        let mut length: libc::c_ulong = 0;
        // SAFETY: `length` is a live local buffer matching the driver's
        // `unsigned long` output for `IOC_GET_DATA_LENGTH`.
        self.ioctl(IOC_GET_DATA_LENGTH, core::ptr::addr_of_mut!(length).cast())?;
        Ok(length as u64)
    }

    fn timer(&mut self) -> io::Result<u64> {
        let mut timer: u64 = 0;
        // SAFETY: `timer` is a live local 64-bit buffer; the vendor passes an
        // `unsigned long long` and treats the result as a 64-bit millisecond
        // timestamp.
        self.ioctl(IOC_GETTIMER, core::ptr::addr_of_mut!(timer).cast())?;
        Ok(timer)
    }

    fn status(&mut self) -> io::Result<i32> {
        let mut status: i32 = 0;
        // SAFETY: `status` is a live local `int` output buffer.
        self.ioctl(IOC_GET_STATUS, core::ptr::addr_of_mut!(status).cast())?;
        Ok(status)
    }

    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        loop {
            // SAFETY: `buf` is a live writable buffer owned by the caller and
            // `self.file` holds a live read-mode device fd for the duration.
            let result = unsafe {
                libc::read(
                    self.file.as_raw_fd(),
                    buf.as_mut_ptr().cast::<core::ffi::c_void>(),
                    buf.len(),
                )
            };
            if result >= 0 {
                return Ok(result as usize);
            }
            let source = io::Error::last_os_error();
            if source.raw_os_error() == Some(libc::EINTR) {
                continue;
            }
            return Err(source);
        }
    }

    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        loop {
            // SAFETY: `buf` is a live readable buffer owned by the caller and
            // `self.file` holds a live write-mode device fd for the duration.
            let result = unsafe {
                libc::write(
                    self.file.as_raw_fd(),
                    buf.as_ptr() as *const core::ffi::c_void,
                    buf.len(),
                )
            };
            if result >= 0 {
                return Ok(result as usize);
            }
            let source = io::Error::last_os_error();
            if source.raw_os_error() == Some(libc::EINTR) {
                continue;
            }
            return Err(source);
        }
    }
}

#[cfg(test)]
mod tests;
