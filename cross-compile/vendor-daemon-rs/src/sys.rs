//! Safe wrappers for the small slice of libc the server needs: `poll(2)`
//! and AF_UNIX listener creation with the C daemon's backlog.
//!
//! With [`crate::ring`], this is the only module allowed to contain `unsafe`.

use std::ffi::CString;
use std::io;
use std::os::fd::{FromRawFd, RawFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::net::UnixListener;
use std::path::Path;

/// `poll(2)` input event: data available to read.
pub const POLLIN: i16 = libc::POLLIN;
/// `poll(2)` output event: a write would not block.
pub const POLLOUT: i16 = libc::POLLOUT;
/// `poll(2)` result event: the peer hung up.
pub const POLLHUP: i16 = libc::POLLHUP;
/// `poll(2)` result event: an error is pending.
pub const POLLERR: i16 = libc::POLLERR;

/// One `poll(2)` entry: a descriptor, its interest mask, and its result mask.
#[derive(Debug, Clone, Copy)]
pub struct PollFd {
    /// Descriptor to watch.
    pub fd: RawFd,
    /// Events of interest (see the `POLL*` constants).
    pub events: i16,
    /// Events that occurred; filled in by [`poll`].
    pub revents: i16,
}

impl PollFd {
    /// A new entry watching `fd` for `events`.
    pub fn new(fd: RawFd, events: i16) -> Self {
        Self {
            fd,
            events,
            revents: 0,
        }
    }
}

/// Wait for readiness on `fds` (see `poll(2)`).
///
/// Returns the number of ready descriptors, or an `io::Error` (possibly
/// [`io::ErrorKind::Interrupted`], which callers typically retry) on
/// failure.
pub fn poll(fds: &mut [PollFd], timeout_ms: i32) -> io::Result<i32> {
    let mut raw: Vec<libc::pollfd> = fds
        .iter()
        .map(|entry| libc::pollfd {
            fd: entry.fd as libc::c_int,
            events: entry.events as libc::c_short,
            revents: 0,
        })
        .collect();
    // SAFETY: `raw` holds `raw.len()` valid, initialized `libc::pollfd`
    // structs; `libc::poll` reads them, writes the `revents` fields back into
    // the same storage, and does not retain the pointer beyond the call. The
    // vector outlives the call in this scope.
    let ready = unsafe { libc::poll(raw.as_mut_ptr(), raw.len() as libc::nfds_t, timeout_ms) };
    if ready < 0 {
        return Err(io::Error::last_os_error());
    }
    for (entry, polled) in fds.iter_mut().zip(raw.iter()) {
        entry.revents = polled.revents;
    }
    Ok(ready)
}

/// Create a listening AF_UNIX socket at `path` with the C daemon's backlog of
/// 4, removing any stale socket file first (C `create_unix_socket`).
pub fn unix_listener(path: &Path) -> io::Result<UnixListener> {
    // SAFETY: `libc::socket` returns a fresh descriptor or -1 with `errno`;
    // every failure path below closes the descriptor before returning. The
    // `sockaddr_un` buffer is zero-initialized, the family is set, and the
    // path (including its NUL terminator) is checked to fit `sun_path` before
    // the copy. `libc::listen` uses the backlog 4 from the C daemon.
    let fd = unsafe {
        let fd = libc::socket(libc::AF_UNIX, libc::SOCK_STREAM, 0);
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        // Remove a stale socket file so bind() succeeds after an unclean
        // shutdown; a missing file is fine.
        let _ = std::fs::remove_file(path);
        let c_path = match CString::new(path.as_os_str().as_bytes()) {
            Ok(c_path) => c_path,
            Err(err) => {
                libc::close(fd);
                return Err(io::Error::new(io::ErrorKind::InvalidInput, err));
            }
        };
        let bytes = c_path.as_bytes();
        let mut addr: libc::sockaddr_un = std::mem::zeroed();
        addr.sun_family = libc::AF_UNIX as libc::sa_family_t;
        if bytes.len() >= addr.sun_path.len() {
            libc::close(fd);
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "socket path too long",
            ));
        }
        std::ptr::copy_nonoverlapping(
            bytes.as_ptr(),
            addr.sun_path.as_mut_ptr() as *mut u8,
            bytes.len(),
        );
        let result = libc::bind(
            fd,
            &addr as *const libc::sockaddr_un as *const libc::sockaddr,
            std::mem::size_of::<libc::sockaddr_un>() as libc::socklen_t,
        );
        if result < 0 {
            let err = io::Error::last_os_error();
            libc::close(fd);
            return Err(err);
        }
        if libc::listen(fd, 4) < 0 {
            let err = io::Error::last_os_error();
            libc::close(fd);
            let _ = std::fs::remove_file(path);
            return Err(err);
        }
        fd
    };
    // SAFETY: `fd` is a freshly created, bound, and listening AF_UNIX socket
    // descriptor owned by this call; handing ownership to `UnixListener` is
    // sound and the listener closes it on drop.
    Ok(unsafe { UnixListener::from_raw_fd(fd) })
}
