// SPDX-License-Identifier: GPL-3.0-or-later
//! `/dev/uio0` register-window mapping and Anyka system-register writes.

use std::fs::{self, File, OpenOptions};
use std::io;
use std::os::fd::AsRawFd;
use std::path::Path;
use std::ptr;

use thiserror::Error;

const UIO_DEVICE: &str = "/dev/uio0";
const UIO_MAPS_DIR: &str = "/sys/class/uio/uio0/maps";
const MAX_MAPS: usize = 256;
const IOC_WRITE: u32 = 1;

const fn ioc(direction: u32, ty: u8, nr: u8, size: usize) -> u32 {
    (direction << 30) | ((ty as u32) << 8) | (nr as u32) | ((size as u32) << 16)
}

#[repr(C)]
struct SysregWrite {
    paddr: u32,
    val: u32,
    mask: u32,
}

const AKUIO_SYSREG_WRITE: u32 = ioc(IOC_WRITE, b'U', 100, std::mem::size_of::<SysregWrite>());

#[derive(Debug, Error)]
pub enum UioError {
    #[error("UIO I/O error: {0}")]
    Io(#[from] io::Error),
    #[error("UIO map for physical address {0:#x} not found")]
    MapNotFound(u32),
    #[error("invalid UIO attribute {0}: {1}")]
    InvalidAttribute(String, String),
    #[error("mapped register window is too small: got {actual}, need {minimum}")]
    WindowTooSmall { actual: usize, minimum: usize },
}

/// An open `/dev/uio0` handle. It also carries the system-register write ioctl.
pub struct UioDevice {
    file: File,
}

impl UioDevice {
    pub fn open() -> Result<Self, UioError> {
        Self::open_path(Path::new(UIO_DEVICE))
    }

    pub fn open_path(path: &Path) -> Result<Self, UioError> {
        let file = OpenOptions::new().read(true).write(true).open(path)?;
        Ok(Self { file })
    }

    /// Read-modify-write one system register through the UIO kernel driver.
    pub fn sysreg_write(&self, paddr: u32, value: u32, mask: u32) -> io::Result<()> {
        let mut argument = SysregWrite {
            paddr,
            val: value,
            mask,
        };
        // SAFETY: the ioctl number and SysregWrite layout match the Anyka ABI.
        let result = unsafe {
            libc::ioctl(
                self.file.as_raw_fd(),
                AKUIO_SYSREG_WRITE as libc::c_ulong,
                &mut argument as *mut SysregWrite,
            )
        };
        if result < 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(())
        }
    }

    /// Map the UIO window whose sysfs `addr` matches `physical`.
    pub fn map_by_phys(
        &self,
        physical: u32,
        requested_size: usize,
    ) -> Result<MappedRegs, UioError> {
        if requested_size == 0 {
            return Err(
                io::Error::new(io::ErrorKind::InvalidInput, "UIO mapping size is zero").into(),
            );
        }
        let maps_dir = Path::new(UIO_MAPS_DIR);
        let mut found = None;
        for index in 0..MAX_MAPS {
            let addr_path = maps_dir.join(format!("map{index}/addr"));
            let text = match fs::read_to_string(&addr_path) {
                Ok(text) => text,
                Err(error) if error.kind() == io::ErrorKind::NotFound => break,
                Err(error) => return Err(error.into()),
            };
            let addr = parse_hex(&text).ok_or_else(|| {
                UioError::InvalidAttribute(addr_path.display().to_string(), text.clone())
            })?;
            if addr == physical {
                found = Some(index);
                break;
            }
        }
        let map_index = found.ok_or(UioError::MapNotFound(physical))?;
        let map_dir = maps_dir.join(format!("map{map_index}"));
        let size_path = map_dir.join("size");
        let size_text = fs::read_to_string(&size_path)?;
        let map_size = parse_hex(&size_text).ok_or_else(|| {
            UioError::InvalidAttribute(size_path.display().to_string(), size_text.clone())
        })?;
        let offset_path = map_dir.join("offset");
        let map_offset = match fs::read_to_string(&offset_path) {
            Ok(text) => parse_hex(&text).ok_or_else(|| {
                UioError::InvalidAttribute(offset_path.display().to_string(), text.clone())
            })?,
            Err(error) if error.kind() == io::ErrorKind::NotFound => 0,
            Err(error) => return Err(error.into()),
        };

        let page_size = page_size()?;
        let kernel_aligned = align_up(map_size as usize, page_size).unwrap_or(0);
        let mut map_len = requested_size;
        if kernel_aligned != 0 && kernel_aligned < map_len {
            map_len = kernel_aligned;
        }
        if map_len == 0 {
            return Err(UioError::InvalidAttribute(
                size_path.display().to_string(),
                size_text,
            ));
        }
        let file_offset = (map_index as i64)
            .checked_mul(page_size as i64)
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "UIO offset overflow"))?;
        if !(0..=i64::from(i32::MAX)).contains(&file_offset) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "UIO mmap offset exceeds the supported range",
            )
            .into());
        }
        // SAFETY: mmap is called with a live fd, page-aligned offset and valid length.
        let base = unsafe {
            libc::mmap(
                ptr::null_mut(),
                map_len,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_SHARED,
                self.file.as_raw_fd(),
                file_offset as libc::off_t,
            )
        };
        if base == libc::MAP_FAILED {
            return Err(io::Error::last_os_error().into());
        }
        let usable_total = usize::min(map_len, map_size as usize);
        let offset = map_offset as usize;
        if offset >= usable_total {
            // SAFETY: base/map_len are exactly the values returned by mmap.
            unsafe {
                libc::munmap(base, map_len);
            }
            return Err(UioError::WindowTooSmall {
                actual: usable_total,
                minimum: requested_size,
            });
        }
        Ok(MappedRegs {
            base: base.cast::<u8>(),
            offset,
            len: usable_total - offset,
            map_len,
        })
    }
}

/// A mapped device window. Out-of-range or unaligned accesses are ignored,
/// matching the vendor register callbacks' range checks.
pub struct MappedRegs {
    base: *mut u8,
    offset: usize,
    len: usize,
    map_len: usize,
}

// SAFETY: the mapping is owned by this value and remains valid while moved.
unsafe impl Send for MappedRegs {}

impl Drop for MappedRegs {
    fn drop(&mut self) {
        // SAFETY: base/map_len are exactly the values returned by mmap.
        unsafe {
            libc::munmap(self.base as *mut std::ffi::c_void, self.map_len);
        }
    }
}

impl MappedRegs {
    pub fn len(&self) -> usize {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    pub fn read_u32(&self, field_offset: usize) -> u32 {
        if field_offset & 3 != 0 {
            return 0;
        }
        let Some(end) = field_offset.checked_add(4) else {
            return 0;
        };
        if end > self.len {
            return 0;
        }
        // SAFETY: bounds and alignment were checked and the mapping is live.
        unsafe { ptr::read_volatile(self.base.add(self.offset + field_offset) as *const u32) }
    }

    pub fn write_u32(&self, field_offset: usize, value: u32) {
        if field_offset & 3 != 0 {
            return;
        }
        let Some(end) = field_offset.checked_add(4) else {
            return;
        };
        if end > self.len {
            return;
        }
        // SAFETY: bounds and alignment were checked and the mapping is live.
        unsafe {
            ptr::write_volatile(self.base.add(self.offset + field_offset) as *mut u32, value);
        }
    }
}

fn parse_hex(text: &str) -> Option<u32> {
    let trimmed = text.trim();
    let digits = trimmed
        .strip_prefix("0x")
        .or_else(|| trimmed.strip_prefix("0X"))
        .unwrap_or(trimmed);
    u32::from_str_radix(digits, 16).ok()
}

fn page_size() -> Result<usize, UioError> {
    // SAFETY: sysconf has no pointer arguments.
    let value = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
    usize::try_from(value)
        .ok()
        .filter(|size| *size != 0)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "invalid page size").into())
}

fn align_up(value: usize, align: usize) -> Option<usize> {
    value
        .checked_add(align.checked_sub(1)?)
        .map(|rounded| rounded & !(align - 1))
}

#[cfg(test)]
mod tests;
