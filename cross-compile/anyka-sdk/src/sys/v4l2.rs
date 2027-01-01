// SPDX-License-Identifier: GPL-3.0-or-later
//! 32-bit ARM V4L2 structures, ioctl constants, and safe ioctl wrappers.

use std::fs::{File, OpenOptions};
use std::io;
use std::os::fd::AsRawFd;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use thiserror::Error;

const V4L2_DEVICE: &str = "/dev/video0";

pub(crate) const V4L2_BUF_TYPE_VIDEO_CAPTURE: u32 = 0x1;
pub(crate) const V4L2_MEMORY_USERPTR: u32 = 0x2;
pub(crate) const V4L2_FIELD_INTERLACED: u32 = 0x4;
pub(crate) const V4L2_PIX_FMT_YUYV: u32 = 0x5659_5559;
pub(crate) const V4L2_CAP_VIDEO_CAPTURE: u32 = 0x1;

pub(crate) const VIDIOC_QUERYCAP: u32 = 0x8068_5600;
pub(crate) const VIDIOC_CROPCAP: u32 = 0xc02c_563a;
pub(crate) const VIDIOC_S_CROP: u32 = 0x4014_563c;
pub(crate) const VIDIOC_S_FMT: u32 = 0xc0cc_5605;
pub(crate) const VIDIOC_S_PARM: u32 = 0xc0cc_5616;
pub(crate) const VIDIOC_REQBUFS: u32 = 0xc014_5608;
pub(crate) const VIDIOC_QBUF: u32 = 0xc044_560f;
pub(crate) const VIDIOC_DQBUF: u32 = 0xc044_5611;
pub(crate) const VIDIOC_STREAMON: u32 = 0x4004_5612;
pub(crate) const VIDIOC_STREAMOFF: u32 = 0x4004_5613;

const PCID_CH2_OUTPUT_FMT: u32 = 1;

#[derive(Debug, Error)]
pub(crate) enum V4l2Error {
    #[error("V4L2 open failed for {path}: {source}")]
    Open {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("V4L2 {operation} failed: {source}")]
    Ioctl {
        operation: &'static str,
        #[source]
        source: io::Error,
    },
}

#[allow(dead_code)]
#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct V4l2Buffer {
    pub(crate) index: u32,
    pub(crate) kind: u32,
    pub(crate) bytesused: u32,
    pub(crate) flags: u32,
    pub(crate) field: u32,
    pub(crate) timestamp_sec: i32,
    pub(crate) timestamp_usec: i32,
    pub(crate) timecode: [u8; 16],
    pub(crate) sequence: u32,
    pub(crate) memory: u32,
    pub(crate) userptr: u32,
    pub(crate) length: u32,
    pub(crate) input: u32,
    pub(crate) reserved: u32,
}

#[allow(dead_code)]
#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct V4l2RequestBuffers {
    pub(crate) count: u32,
    pub(crate) kind: u32,
    pub(crate) memory: u32,
    pub(crate) reserved: [u32; 2],
}

#[allow(dead_code)]
#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct V4l2PixFormat {
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) pixelformat: u32,
    pub(crate) field: u32,
    pub(crate) bytesperline: u32,
    pub(crate) sizeimage: u32,
    pub(crate) colorspace: u32,
    pub(crate) priv_: u32,
}

#[allow(dead_code)]
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub(crate) struct V4l2Format {
    pub(crate) kind: u32,
    pub(crate) pix: V4l2PixFormat,
    pub(crate) reserved: [u8; 168],
}

#[allow(dead_code)]
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub(crate) struct V4l2Streamparm {
    pub(crate) kind: u32,
    pub(crate) raw: [u8; 200],
}

impl V4l2Streamparm {
    pub(crate) fn ch2_output(width: u32, height: u32) -> Self {
        let mut parm = Self {
            kind: V4L2_BUF_TYPE_VIDEO_CAPTURE,
            raw: [0; 200],
        };
        parm.raw[0..4].copy_from_slice(&PCID_CH2_OUTPUT_FMT.to_ne_bytes());
        parm.raw[4..8].copy_from_slice(&width.to_ne_bytes());
        parm.raw[8..12].copy_from_slice(&height.to_ne_bytes());
        parm
    }
}

#[allow(dead_code)]
#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct V4l2Rect {
    pub(crate) left: i32,
    pub(crate) top: i32,
    pub(crate) width: u32,
    pub(crate) height: u32,
}

#[allow(dead_code)]
#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct V4l2Cropcap {
    pub(crate) kind: u32,
    pub(crate) bounds: V4l2Rect,
    pub(crate) defrect: V4l2Rect,
    pub(crate) pixelaspect: [u32; 2],
}

#[allow(dead_code)]
#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct V4l2Crop {
    pub(crate) kind: u32,
    pub(crate) rect: V4l2Rect,
}

#[allow(dead_code)]
#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct V4l2Capability {
    pub(crate) driver: [u8; 16],
    pub(crate) card: [u8; 32],
    pub(crate) bus_info: [u8; 32],
    pub(crate) version: u32,
    pub(crate) capabilities: u32,
    pub(crate) device_caps: u32,
    pub(crate) reserved: [u32; 3],
}

/// An open `/dev/video0` handle. All V4L2 ioctls go through this type.
pub(crate) struct V4l2Device {
    file: File,
}

impl V4l2Device {
    pub(crate) fn open() -> Result<Self, V4l2Error> {
        Self::open_path(Path::new(V4L2_DEVICE))
    }

    pub(crate) fn open_path(path: &Path) -> Result<Self, V4l2Error> {
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .custom_flags(libc::O_NONBLOCK | libc::O_CLOEXEC)
            .open(path)
            .map_err(|source| V4l2Error::Open {
                path: path.to_path_buf(),
                source,
            })?;
        Ok(Self { file })
    }

    fn ioctl<T>(
        &self,
        operation: &'static str,
        request: u32,
        argument: &mut T,
    ) -> Result<(), V4l2Error> {
        loop {
            // SAFETY: the request number and argument layout match the V4L2 ABI;
            // the file descriptor is live for the lifetime of `self`.
            let result = unsafe {
                libc::ioctl(
                    self.file.as_raw_fd(),
                    request as libc::c_ulong,
                    argument as *mut T,
                )
            };
            if result >= 0 {
                return Ok(());
            }
            let source = io::Error::last_os_error();
            if should_retry_ioctl(&source) {
                continue;
            }
            return Err(V4l2Error::Ioctl { operation, source });
        }
    }

    pub(crate) fn querycap(&self) -> Result<u32, V4l2Error> {
        let mut capability = V4l2Capability::default();
        self.ioctl("VIDIOC_QUERYCAP", VIDIOC_QUERYCAP, &mut capability)?;
        Ok(capability.capabilities)
    }

    pub(crate) fn cropcap_bounds(&self) -> Result<(u32, u32), V4l2Error> {
        let mut cropcap = V4l2Cropcap {
            kind: V4L2_BUF_TYPE_VIDEO_CAPTURE,
            ..Default::default()
        };
        self.ioctl("VIDIOC_CROPCAP", VIDIOC_CROPCAP, &mut cropcap)?;
        Ok((cropcap.bounds.width, cropcap.bounds.height))
    }

    pub(crate) fn set_crop(
        &self,
        left: i32,
        top: i32,
        width: u32,
        height: u32,
    ) -> Result<(), V4l2Error> {
        let mut crop = V4l2Crop {
            kind: V4L2_BUF_TYPE_VIDEO_CAPTURE,
            rect: V4l2Rect {
                left,
                top,
                width,
                height,
            },
        };
        self.ioctl("VIDIOC_S_CROP", VIDIOC_S_CROP, &mut crop)
    }

    pub(crate) fn set_format(&self, width: u32, height: u32) -> Result<(), V4l2Error> {
        let mut format = V4l2Format {
            kind: V4L2_BUF_TYPE_VIDEO_CAPTURE,
            pix: V4l2PixFormat {
                width,
                height,
                pixelformat: V4L2_PIX_FMT_YUYV,
                field: V4L2_FIELD_INTERLACED,
                ..Default::default()
            },
            reserved: [0; 168],
        };
        self.ioctl("VIDIOC_S_FMT", VIDIOC_S_FMT, &mut format)
    }

    pub(crate) fn set_sub_format(&self, width: u32, height: u32) -> Result<(), V4l2Error> {
        let mut parm = V4l2Streamparm::ch2_output(width, height);
        self.ioctl("VIDIOC_S_PARM", VIDIOC_S_PARM, &mut parm)
    }

    pub(crate) fn request_buffers(&self, count: u32) -> Result<(), V4l2Error> {
        let mut request = V4l2RequestBuffers {
            count,
            kind: V4L2_BUF_TYPE_VIDEO_CAPTURE,
            memory: V4L2_MEMORY_USERPTR,
            reserved: [0; 2],
        };
        self.ioctl("VIDIOC_REQBUFS", VIDIOC_REQBUFS, &mut request)
    }

    pub(crate) fn queue_buffer(
        &self,
        index: u32,
        userptr: u32,
        length: u32,
    ) -> Result<(), V4l2Error> {
        let mut buffer = V4l2Buffer {
            index,
            kind: V4L2_BUF_TYPE_VIDEO_CAPTURE,
            memory: V4L2_MEMORY_USERPTR,
            userptr,
            length,
            ..Default::default()
        };
        self.ioctl("VIDIOC_QBUF", VIDIOC_QBUF, &mut buffer)
    }

    pub(crate) fn dequeue_buffer(&self) -> Result<V4l2Buffer, V4l2Error> {
        let mut buffer = V4l2Buffer {
            kind: V4L2_BUF_TYPE_VIDEO_CAPTURE,
            memory: V4L2_MEMORY_USERPTR,
            ..Default::default()
        };
        self.ioctl("VIDIOC_DQBUF", VIDIOC_DQBUF, &mut buffer)?;
        Ok(buffer)
    }

    pub(crate) fn stream_on(&self) -> Result<(), V4l2Error> {
        let mut kind = V4L2_BUF_TYPE_VIDEO_CAPTURE;
        self.ioctl("VIDIOC_STREAMON", VIDIOC_STREAMON, &mut kind)
    }

    pub(crate) fn stream_off(&self) -> Result<(), V4l2Error> {
        let mut kind = V4L2_BUF_TYPE_VIDEO_CAPTURE;
        self.ioctl("VIDIOC_STREAMOFF", VIDIOC_STREAMOFF, &mut kind)
    }

    pub(crate) fn poll_readable(&self, timeout: Duration) -> Result<bool, V4l2Error> {
        let mut pollfd = libc::pollfd {
            fd: self.file.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        let timeout_ms = timeout.as_millis().min(i32::MAX as u128) as i32;
        // SAFETY: pollfd points to one live pollfd and the timeout is a scalar.
        let result = unsafe { libc::poll(&mut pollfd, 1, timeout_ms) };
        if result < 0 {
            return Err(V4l2Error::Ioctl {
                operation: "poll",
                source: io::Error::last_os_error(),
            });
        }
        if result == 0 {
            return Ok(false);
        }
        poll_ready(pollfd.revents)
    }
}

fn poll_ready(revents: i16) -> Result<bool, V4l2Error> {
    if revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL) != 0 {
        return Err(V4l2Error::Ioctl {
            operation: "poll",
            source: io::Error::from_raw_os_error(libc::EIO),
        });
    }
    Ok(revents & libc::POLLIN != 0)
}

fn should_retry_ioctl(error: &io::Error) -> bool {
    error.raw_os_error() == Some(libc::EINTR)
}

#[cfg(test)]
mod tests;
