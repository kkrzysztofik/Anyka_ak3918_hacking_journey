// SPDX-License-Identifier: GPL-3.0-or-later
//! Anyka PMEM allocation through `/dev/ion`.
//!
//! Mirrors the vendor `libakuio` pool: one ION carveout allocation of the
//! reserved region (physical base `0x80000000`), split into 32-byte aligned
//! suballocations. Unlike the vendor library, a failed allocation is not
//! retried at a smaller size: see [`IonPool::new`]. Buffer owners keep the ION
//! mapping alive through an `Arc`.

use std::ffi::c_void;
use std::fs::{self, File, OpenOptions};
use std::io;
use std::os::fd::{AsRawFd, FromRawFd};
use std::ptr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use thiserror::Error;

const ION_DEVICE: &str = "/dev/ion";
const RESERVED_SIZE_PATH: &str = "/sys/ak_info_dump/reserved_mem_size";
const ION_PHYS_BASE: u32 = 0x8000_0000;
const PMEM_ALIGN: usize = 4096;
const SUBALLOC_ALIGN: usize = 32;
const MIN_ALLOC: usize = 4 * 1024 * 1024;
/// `ION_FLAG_CACHED | ION_FLAG_CACHED_NEEDS_SYNC`, the value the vendor library
/// passes. It means to name heap types there, but the field holds buffer flags.
/// The vendor never issues `ION_IOC_SYNC` on these mappings either.
const ION_ALLOC_FLAGS: u32 = 3;

const IOC_WRITE: u32 = 1;
const IOC_READ: u32 = 2;

const fn ioc(direction: u32, ty: u8, nr: u8, size: usize) -> u32 {
    (direction << 30) | ((ty as u32) << 8) | (nr as u32) | ((size as u32) << 16)
}

#[repr(C)]
struct IonAllocationData {
    len: usize,
    align: usize,
    heap_id_mask: u32,
    flags: u32,
    handle: *mut c_void,
}

#[repr(C)]
struct IonFdData {
    handle: *mut c_void,
    fd: libc::c_int,
}

#[repr(C)]
struct IonHandleData {
    handle: *mut c_void,
}

const ION_IOC_ALLOC: u32 = ioc(
    IOC_READ | IOC_WRITE,
    b'I',
    0,
    std::mem::size_of::<IonAllocationData>(),
);
const ION_IOC_FREE: u32 = ioc(
    IOC_READ | IOC_WRITE,
    b'I',
    1,
    std::mem::size_of::<IonHandleData>(),
);
const ION_IOC_MAP: u32 = ioc(
    IOC_READ | IOC_WRITE,
    b'I',
    2,
    std::mem::size_of::<IonFdData>(),
);

#[derive(Debug, Error)]
pub enum IonError {
    #[error("ION I/O error: {0}")]
    Io(#[from] io::Error),
    #[error("invalid reserved memory size in {path}")]
    InvalidReservedSize { path: &'static str },
    #[error("ION allocation of {requested} bytes failed: {source}")]
    AllocationFailed { requested: usize, source: io::Error },
    #[error("ION allocation returned zero length")]
    ZeroLength,
    #[error("ION pool lock is poisoned")]
    LockPoisoned,
    #[error("ION pool is out of memory")]
    OutOfMemory,
    #[error("allocation size is invalid")]
    InvalidSize,
    #[error("buffer size or address exceeds the 32-bit physical address space")]
    TooLarge,
    #[error("another ION pool already owns the reserved region")]
    PoolAlreadyClaimed,
}

static POOL_CLAIMED: AtomicBool = AtomicBool::new(false);

struct PoolClaim;

impl PoolClaim {
    fn acquire() -> Result<Self, IonError> {
        POOL_CLAIMED
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .map(|_| Self)
            .map_err(|_| IonError::PoolAlreadyClaimed)
    }
}

impl Drop for PoolClaim {
    fn drop(&mut self) {
        POOL_CLAIMED.store(false, Ordering::Release);
    }
}

fn claim_pool() -> Result<PoolClaim, IonError> {
    PoolClaim::acquire()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Range {
    start: usize,
    len: usize,
}

#[derive(Debug, Clone)]
struct FreeList {
    ranges: Vec<Range>,
}

impl FreeList {
    fn new(capacity: usize) -> Self {
        let ranges = if capacity == 0 {
            Vec::new()
        } else {
            vec![Range {
                start: 0,
                len: capacity,
            }]
        };
        Self { ranges }
    }

    fn alloc(&mut self, size: usize) -> Option<usize> {
        for index in 0..self.ranges.len() {
            if self.ranges[index].len >= size {
                let start = self.ranges[index].start;
                self.ranges[index].start += size;
                self.ranges[index].len -= size;
                if self.ranges[index].len == 0 {
                    self.ranges.remove(index);
                }
                return Some(start);
            }
        }
        None
    }

    fn free(&mut self, start: usize, len: usize) {
        if len == 0 {
            return;
        }
        let pos = self.ranges.partition_point(|range| range.start < start);
        self.ranges.insert(pos, Range { start, len });
        if pos + 1 < self.ranges.len()
            && self.ranges[pos].start + self.ranges[pos].len == self.ranges[pos + 1].start
        {
            self.ranges[pos].len += self.ranges[pos + 1].len;
            self.ranges.remove(pos + 1);
        }
        if pos > 0
            && self.ranges[pos - 1].start + self.ranges[pos - 1].len == self.ranges[pos].start
        {
            self.ranges[pos - 1].len += self.ranges[pos].len;
            self.ranges.remove(pos);
        }
    }

    fn free_bytes(&self) -> usize {
        self.ranges.iter().map(|range| range.len).sum()
    }
}

struct PoolInner {
    virt: *mut u8,
    map_len: usize,
    phys_base: u32,
    free: Mutex<FreeList>,
    ion_file: File,
    handle: *mut c_void,
    _claim: PoolClaim,
}

// SAFETY: the mapping and ION handle are immutable for the life of the pool;
// the free list is guarded by a mutex, and buffer slices never outlive the Arc.
unsafe impl Send for PoolInner {}
unsafe impl Sync for PoolInner {}

impl Drop for PoolInner {
    fn drop(&mut self) {
        // SAFETY: ptr/len are the exact values returned by mmap.
        unsafe {
            libc::munmap(self.virt as *mut c_void, self.map_len);
        }
        free_ion(&self.ion_file, self.handle);
    }
}

/// Shared pool of physically contiguous DMA buffers.
#[derive(Clone)]
pub struct IonPool {
    inner: Arc<PoolInner>,
}

impl IonPool {
    /// Claim the reserved region, or `AKUIO_PMEM_CAP_MB` of it when set.
    ///
    /// ION does not report the physical address, so it is known only because
    /// the allocation starts at the base of the region. If the request fails,
    /// another process holds part of the region and a smaller block could land
    /// anywhere in it; DMA would then overwrite that process's buffers. With a
    /// cap set, the caller must ensure this is the region's first user.
    pub fn new() -> Result<Self, IonError> {
        let claim = claim_pool()?;
        let reserved_text = fs::read_to_string(RESERVED_SIZE_PATH)?;
        let reserved = parse_reserved(&reserved_text).ok_or(IonError::InvalidReservedSize {
            path: RESERVED_SIZE_PATH,
        })?;
        if reserved == 0 {
            return Err(IonError::InvalidReservedSize {
                path: RESERVED_SIZE_PATH,
            });
        }
        let env_cap = std::env::var("AKUIO_PMEM_CAP_MB")
            .ok()
            .and_then(|text| text.parse::<usize>().ok())
            .filter(|mb| *mb > 0)
            .map(|mb| mb.saturating_mul(1024 * 1024));
        let requested = choose_initial_len(reserved, env_cap);
        if requested == 0 {
            return Err(IonError::InvalidReservedSize {
                path: RESERVED_SIZE_PATH,
            });
        }

        let ion_file = OpenOptions::new().read(true).open(ION_DEVICE)?;
        let mut allocation = IonAllocationData {
            len: requested,
            align: PMEM_ALIGN,
            heap_id_mask: 0xFF,
            flags: ION_ALLOC_FLAGS,
            handle: ptr::null_mut(),
        };
        ion_ioctl(ion_file.as_raw_fd(), ION_IOC_ALLOC, &mut allocation)
            .map_err(|source| IonError::AllocationFailed { requested, source })?;
        let len = allocation.len;
        let handle = allocation.handle;
        if len == 0 || handle.is_null() {
            free_ion(&ion_file, handle);
            return Err(IonError::ZeroLength);
        }

        let mut map_data = IonFdData { handle, fd: -1 };
        if let Err(error) = ion_ioctl(ion_file.as_raw_fd(), ION_IOC_MAP, &mut map_data) {
            free_ion(&ion_file, handle);
            return Err(error.into());
        }
        if map_data.fd < 0 {
            free_ion(&ion_file, handle);
            return Err(IonError::Io(io::Error::new(
                io::ErrorKind::InvalidData,
                "ION map returned a negative fd",
            )));
        }
        // SAFETY: fd was just produced by ION_IOC_MAP and is owned here.
        let map_file = unsafe { File::from_raw_fd(map_data.fd) };
        // SAFETY: mmap is called with a live fd and a non-zero length.
        let ptr = unsafe {
            libc::mmap(
                ptr::null_mut(),
                len,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_SHARED,
                map_file.as_raw_fd(),
                0,
            )
        };
        if ptr == libc::MAP_FAILED {
            let error = io::Error::last_os_error();
            free_ion(&ion_file, handle);
            return Err(error.into());
        }
        drop(map_file);

        let inner = Arc::new(PoolInner {
            virt: ptr.cast::<u8>(),
            map_len: len,
            phys_base: ION_PHYS_BASE,
            free: Mutex::new(FreeList::new(len)),
            ion_file,
            handle,
            _claim: claim,
        });
        Ok(Self { inner })
    }

    pub fn alloc(&self, size: usize) -> Result<IonBuffer, IonError> {
        let len = align_up(size, SUBALLOC_ALIGN).ok_or(IonError::TooLarge)?;
        if len == 0 {
            return Err(IonError::InvalidSize);
        }
        let offset = {
            let mut free = self.inner.free.lock().map_err(|_| IonError::LockPoisoned)?;
            free.alloc(len).ok_or(IonError::OutOfMemory)?
        };
        let offset32 = u32::try_from(offset).map_err(|_| IonError::TooLarge)?;
        let phys = self
            .inner
            .phys_base
            .checked_add(offset32)
            .ok_or(IonError::TooLarge)?;
        // SAFETY: offset+len is inside the mapped region by FreeList construction.
        let virt = unsafe { self.inner.virt.add(offset) };
        Ok(IonBuffer {
            inner: Arc::clone(&self.inner),
            offset,
            len,
            virt,
            phys,
        })
    }

    pub fn capacity(&self) -> usize {
        self.inner.map_len
    }

    pub fn free_bytes(&self) -> usize {
        self.inner
            .free
            .lock()
            .map(|free| free.free_bytes())
            .unwrap_or(0)
    }
}

/// A physically contiguous buffer owned by an [`IonPool`].
pub struct IonBuffer {
    inner: Arc<PoolInner>,
    offset: usize,
    len: usize,
    virt: *mut u8,
    phys: u32,
}

// SAFETY: the mapping is stable and owned by the pool; moving the buffer
// between threads does not alias it through any other owner.
unsafe impl Send for IonBuffer {}
// SAFETY: shared access only exposes read-only slices and addresses through
// `&self`; mutable access requires `&mut IonBuffer`, and the mapping stays
// alive through the pool `Arc` for the buffer's lifetime.
unsafe impl Sync for IonBuffer {}

impl IonBuffer {
    pub fn phys(&self) -> u32 {
        self.phys
    }

    pub fn len(&self) -> usize {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    pub fn offset(&self) -> usize {
        self.offset
    }

    pub fn bytes(&self) -> &[u8] {
        // SAFETY: virt/len cover a live mapping owned through `inner`.
        unsafe { std::slice::from_raw_parts(self.virt, self.len) }
    }

    pub fn bytes_mut(&mut self) -> &mut [u8] {
        // SAFETY: &mut self ensures exclusive access; mapping is live.
        unsafe { std::slice::from_raw_parts_mut(self.virt, self.len) }
    }
}

impl Drop for IonBuffer {
    fn drop(&mut self) {
        if let Ok(mut free) = self.inner.free.lock() {
            free.free(self.offset, self.len);
        }
    }
}

fn ion_ioctl<T>(fd: libc::c_int, request: u32, argument: &mut T) -> io::Result<()> {
    // SAFETY: the ioctl number and argument layout match the ION userspace ABI.
    let result = unsafe {
        libc::ioctl(
            fd,
            request as libc::c_ulong,
            argument as *mut T as *mut c_void,
        )
    };
    if result < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

fn free_ion(ion_file: &File, handle: *mut c_void) {
    if handle.is_null() {
        return;
    }
    let mut data = IonHandleData { handle };
    let _ = ion_ioctl(ion_file.as_raw_fd(), ION_IOC_FREE, &mut data);
}

fn align_up(value: usize, align: usize) -> Option<usize> {
    value
        .checked_add(align.checked_sub(1)?)
        .map(|rounded| rounded & !(align - 1))
}

fn left_align(value: usize, align: usize) -> usize {
    value / align * align
}

fn parse_reserved(text: &str) -> Option<usize> {
    let trimmed = text.trim();
    let digits = trimmed
        .strip_prefix("0x")
        .or_else(|| trimmed.strip_prefix("0X"))
        .unwrap_or(trimmed);
    usize::from_str_radix(digits, 16).ok()
}

fn choose_initial_len(kernel_reserved: usize, env_cap: Option<usize>) -> usize {
    let mut requested = kernel_reserved;
    if let Some(cap) = env_cap
        && cap > 0
        && cap < requested
    {
        requested = cap;
    }
    requested = left_align(requested, PMEM_ALIGN);
    if requested < MIN_ALLOC && kernel_reserved >= MIN_ALLOC {
        requested = MIN_ALLOC;
    }
    if requested > kernel_reserved {
        requested = left_align(kernel_reserved, PMEM_ALIGN);
    }
    requested
}

#[cfg(test)]
mod tests;
