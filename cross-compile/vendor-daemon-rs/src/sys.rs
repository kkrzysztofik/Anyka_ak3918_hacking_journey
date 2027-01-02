//! Safe wrappers for the small slice of libc the daemon needs: `poll(2)`,
//! AF_UNIX listener creation with the C daemon's backlog, process exit,
//! shutdown signals, and the local-time helper for log timestamps.
//!
//! With [`crate::ring`], this is the only module allowed to contain `unsafe`.

#[cfg(test)]
mod tests;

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
/// Exit the process immediately with `code`, running no destructors, no
/// `atexit` handlers, and no stdio flushes.
///
/// This is the crash-only exit path: the C daemon's `_exit()` (and its
/// signal handler's second-signal `_exit(128 + sig)`), which leaves the
/// shared ring mapped for the next daemon generation to inherit.
pub fn exit_now(code: i32) -> ! {
    // SAFETY: `_exit` is async-signal-safe and terminates the process;
    // no Rust state is touched after the call, so there are no invariants
    // to uphold beyond passing a valid exit code.
    unsafe { libc::_exit(code) }
}

/// Process-wide shutdown signalling, ported from the C `main.c` signal
/// handler.
///
/// The first SIGINT/SIGTERM/SIGHUP sets the shared shutdown flag that
/// [`crate::server::Server::run_until`] polls; a second signal exits
/// immediately with `128 + signum` (async-signal-safe, matching C) so a
/// daemon parked in a blocking SDK call cannot ignore SIGTERM. SIGPIPE is
/// ignored so socket writes fail with EPIPE instead of killing the process.
pub mod signals {
    use std::sync::atomic::{AtomicBool, Ordering};

    static SHUTDOWN: AtomicBool = AtomicBool::new(false);

    /// The shared shutdown flag; [`crate::server::Server::run_until`] treats
    /// it as set once a shutdown signal arrived.
    pub fn shutdown_flag() -> &'static AtomicBool {
        &SHUTDOWN
    }

    /// Set the shutdown flag, or exit immediately on a repeated signal.
    extern "C" fn handle(signum: libc::c_int) {
        if SHUTDOWN.swap(true, Ordering::Relaxed) {
            // Second signal: exit now, like C's `_exit(128 + sig)`.
            super::exit_now(128 + signum);
        }
    }

    /// Clear the shutdown flag between tests.
    #[cfg(test)]
    pub(crate) fn reset_for_test() {
        SHUTDOWN.store(false, Ordering::Release);
    }

    /// Deliver one signal to the calling thread in tests.
    #[cfg(test)]
    pub(crate) fn raise_for_test(signum: libc::c_int) -> std::io::Result<()> {
        // SAFETY: `raise` delivers `signum` to the calling thread; the installed
        // handlers only set the atomic shutdown flag (a second signal exits).
        if unsafe { libc::raise(signum) } == 0 {
            Ok(())
        } else {
            Err(std::io::Error::last_os_error())
        }
    }

    /// Install the SIGINT/SIGTERM/SIGHUP handlers and ignore SIGPIPE.
    ///
    /// Mirrors the C `main.c` setup (no `SA_RESTART`, so `poll(2)` returns
    /// EINTR and the loop re-checks the flag). Call once before the poll
    /// loop; the flag starts clear.
    pub fn install() {
        // SAFETY: `handle` is a valid C function pointer of the expected
        // signature; `sa` is zeroed and fully initialized before use; the
        // signal numbers are valid; `null_mut` is the documented "no old
        // action" argument; `sigemptyset` initializes the mask in place.
        unsafe {
            let mut sa: libc::sigaction = std::mem::zeroed();
            sa.sa_sigaction = handle as *const () as usize;
            libc::sigemptyset(&mut sa.sa_mask);
            libc::sigaction(libc::SIGINT, &sa, std::ptr::null_mut());
            libc::sigaction(libc::SIGTERM, &sa, std::ptr::null_mut());
            libc::sigaction(libc::SIGHUP, &sa, std::ptr::null_mut());
            libc::signal(libc::SIGPIPE, libc::SIG_IGN);
        }
    }
}

/// Broken-down local time for log timestamps, from `localtime_r(3)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LocalTime {
    /// Full year, e.g. 2027.
    pub year: u32,
    /// Month, 1-12.
    pub month: u32,
    /// Day of month, 1-31.
    pub day: u32,
    /// Hour, 0-23.
    pub hour: u32,
    /// Minute, 0-59.
    pub minute: u32,
    /// Second, 0-60.
    pub second: u32,
}

/// The current local time, or `None` when the clock cannot be read.
///
/// [`libc::localtime_r`] is thread-safe and needs no prior `tzset`; the
/// timezone comes from the process environment (`TZ`).
pub fn local_time() -> Option<LocalTime> {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?;
    let secs: libc::time_t = secs.as_secs().try_into().unwrap_or(libc::time_t::MAX);
    // SAFETY: every `tm` field is an integer or a nullable pointer, so the
    // zeroed placeholder is valid; `localtime_r` overwrites it fully.
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    // SAFETY: `localtime_r` writes at most one `tm` through the valid stack
    // pointer given and returns null on failure, which is checked below.
    let ok = unsafe { libc::localtime_r(&secs, &mut tm) };
    if ok.is_null() {
        return None;
    }
    Some(LocalTime {
        year: u32::try_from(tm.tm_year + 1900).unwrap_or(0),
        month: u32::try_from(tm.tm_mon + 1).unwrap_or(0),
        day: u32::try_from(tm.tm_mday).unwrap_or(0),
        hour: u32::try_from(tm.tm_hour).unwrap_or(0),
        minute: u32::try_from(tm.tm_min).unwrap_or(0),
        second: u32::try_from(tm.tm_sec).unwrap_or(0),
    })
}
