// SPDX-License-Identifier: GPL-3.0-or-later
//! Worker threads with the vendor encoder stack size and best-effort priority.

use std::io;
use std::thread::{Builder, JoinHandle};

/// Stack size used by the vendor encoder threads (200 KiB).
pub(crate) const ENCODER_STACK_SIZE: usize = 200 * 1024;
/// Real-time priority requested for encoder workers.
pub(crate) const ENCODER_PRIORITY: i32 = 90;

/// Spawn a named worker with the encoder stack size and best-effort RR priority.
///
/// Priority elevation is best-effort: unprivileged processes keep the inherited
/// scheduling policy and the worker still runs.
pub(crate) fn spawn_worker<T, F>(name: &str, work: F) -> io::Result<JoinHandle<T>>
where
    T: Send + 'static,
    F: FnOnce() -> T + Send + 'static,
{
    Builder::new()
        .name(name.to_owned())
        .stack_size(ENCODER_STACK_SIZE)
        .spawn(move || {
            let _ = set_current_priority();
            work()
        })
}

/// Try to switch the calling thread to `SCHED_RR` at [`ENCODER_PRIORITY`].
pub(crate) fn set_current_priority() -> io::Result<()> {
    let param = libc::sched_param {
        sched_priority: ENCODER_PRIORITY,
    };
    // SAFETY: pthread_self returns the calling thread's valid identifier and
    // `param` points to a live sched_param for the duration of the call.
    let result =
        unsafe { libc::pthread_setschedparam(libc::pthread_self(), libc::SCHED_RR, &param) };
    if result == 0 {
        Ok(())
    } else {
        Err(io::Error::from_raw_os_error(result))
    }
}

#[cfg(test)]
mod tests;
