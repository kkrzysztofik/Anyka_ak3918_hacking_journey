//! Dependency-free logging compatible with the C daemon's log environment.
//!
//! `VENDOR_DAEMON_LOG_FILE` selects the log path (default
//! `/mnt/logs/vendor_daemon.log`), opened in append mode 0644; open failures
//! fall back to stderr. `VENDOR_DAEMON_LOG_LEVEL` selects the threshold
//! (`trace`/`debug`/`info`/`warn`/`error`, case-insensitive; default `info`,
//! and unknown names resolve to `info` exactly as C's `resolve_log_level`
//! does). Lines are `YYYY-MM-DD HH:MM:SS LEVEL message` with the level
//! left-aligned to five characters like the C `%-5s` file format.
//!
//! The module never redirects the process stdout/stderr and never calls
//! vendor SDK logging; the daemon owns its own log lines. [`init`] installs
//! the process-wide logger on first use; handlers and push workers share it
//! through the same entry point.

#[cfg(test)]
mod tests;

use std::fs::{File, OpenOptions};
use std::io::{self, Stderr, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::PathBuf;
use std::sync::{Mutex, MutexGuard, OnceLock, PoisonError};

use crate::sys;

/// Default log file path (the C daemon's `VENDOR_DAEMON_LOG_FILE` default).
pub const DEFAULT_LOG_FILE: &str = "/mnt/logs/vendor_daemon.log";
/// Environment variable overriding the log file path.
pub const LOG_FILE_ENV: &str = "VENDOR_DAEMON_LOG_FILE";
/// Environment variable overriding the log level.
pub const LOG_LEVEL_ENV: &str = "VENDOR_DAEMON_LOG_LEVEL";

/// Log severity, ordered `Trace` < `Debug` < `Info` < `Warn` < `Error`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Level {
    /// Finest-grained detail.
    Trace,
    /// Debug detail.
    Debug,
    /// Informational lifecycle messages.
    Info,
    /// Warning conditions.
    Warn,
    /// Error conditions.
    Error,
}

impl Level {
    /// Parse the C level names case-insensitively (`trace`..`error`).
    ///
    /// Unknown or empty names are `None`; callers resolve them to the
    /// default like C's `resolve_log_level`.
    pub fn parse(name: &str) -> Option<Level> {
        match name.to_ascii_lowercase().as_str() {
            "trace" => Some(Level::Trace),
            "debug" => Some(Level::Debug),
            "info" => Some(Level::Info),
            "warn" => Some(Level::Warn),
            "error" => Some(Level::Error),
            _ => None,
        }
    }

    /// The C-compatible label, always five characters wide.
    fn label(self) -> &'static str {
        match self {
            Level::Trace => "TRACE",
            Level::Debug => "DEBUG",
            Level::Info => "INFO",
            Level::Warn => "WARN",
            Level::Error => "ERROR",
        }
    }
}

/// Resolve the log path from `VENDOR_DAEMON_LOG_FILE` (`None` or empty uses
/// [`DEFAULT_LOG_FILE`]).
pub fn log_path_from(env_value: Option<&str>) -> PathBuf {
    match env_value {
        Some(value) if !value.is_empty() => PathBuf::from(value),
        _ => PathBuf::from(DEFAULT_LOG_FILE),
    }
}

/// Resolve the log level from `VENDOR_DAEMON_LOG_LEVEL`.
///
/// Unset, empty, or unknown names resolve to [`Level::Info`], matching the
/// C `resolve_log_level` fallback.
pub fn level_from(env_value: Option<&str>) -> Level {
    env_value.and_then(Level::parse).unwrap_or(Level::Info)
}

/// Format one log line: optional timestamp, level, message, newline.
///
/// The level is left-aligned to five characters (`INFO  message`) like the
/// C `%-5s` file format; without a clock the line is just `LEVEL message`.
pub fn format_line(level: Level, message: &str, time: Option<&sys::LocalTime>) -> String {
    let mut line = String::with_capacity(32 + message.len());
    if let Some(time) = time {
        use std::fmt::Write as _;
        let _ = write!(
            line,
            "{:04}-{:02}-{:02} {:02}:{:02}:{:02} ",
            time.year, time.month, time.day, time.hour, time.minute, time.second
        );
    }
    let label = level.label();
    line.push_str(label);
    // Pad the label to five characters like C's `%-5s`.
    for _ in label.len()..5 {
        line.push(' ');
    }
    line.push(' ');
    line.push_str(message);
    line.push('\n');
    line
}

/// The log sink: an append-mode file or the stderr fallback.
enum Sink {
    /// Append-mode log file (0644 at creation).
    File(File),
    /// Fallback when the log file cannot be opened.
    Stderr(Stderr),
}

/// Lock the sink, tolerating poisoning (a panicking logger thread must not
/// silence the daemon's log).
fn lock(sink: &Mutex<Sink>) -> MutexGuard<'_, Sink> {
    sink.lock().unwrap_or_else(PoisonError::into_inner)
}

/// An append-mode logger with a level threshold and a stderr fallback.
///
/// Build one with [`Logger::from_env`] (or [`init`] for the process-wide
/// logger); [`Logger::log`] filters by level and best-effort writes one
/// line.
pub struct Logger {
    level: Level,
    sink: Mutex<Sink>,
}

impl Logger {
    /// A logger configured from the `VENDOR_DAEMON_LOG_FILE` and
    /// `VENDOR_DAEMON_LOG_LEVEL` environment variables.
    pub fn from_env() -> Self {
        Self::new(
            level_from(std::env::var(LOG_LEVEL_ENV).ok().as_deref()),
            log_path_from(std::env::var(LOG_FILE_ENV).ok().as_deref()),
        )
    }

    /// A logger writing to `path` in append mode (0644 at creation), falling
    /// back to stderr when the file cannot be opened.
    pub fn new(level: Level, path: PathBuf) -> Self {
        let sink = OpenOptions::new()
            .append(true)
            .create(true)
            .mode(0o644)
            .open(&path)
            .map_or_else(|_| Sink::Stderr(io::stderr()), Sink::File);
        Self {
            level,
            sink: Mutex::new(sink),
        }
    }

    /// Write one line at `level` when it passes the threshold.
    ///
    /// Write failures are ignored: log lines are best-effort and must never
    /// take the daemon down.
    pub fn log(&self, level: Level, message: &str) {
        if level < self.level {
            return;
        }
        let line = format_line(level, message, sys::local_time().as_ref());
        let _ = match &mut *lock(&self.sink) {
            Sink::File(file) => file.write_all(line.as_bytes()).and_then(|()| file.flush()),
            Sink::Stderr(stderr) => stderr.write_all(line.as_bytes()),
        };
    }

    /// Log at [`Level::Trace`].
    pub fn trace(&self, message: &str) {
        self.log(Level::Trace, message);
    }

    /// Log at [`Level::Debug`].
    pub fn debug(&self, message: &str) {
        self.log(Level::Debug, message);
    }

    /// Log at [`Level::Info`].
    pub fn info(&self, message: &str) {
        self.log(Level::Info, message);
    }

    /// Log at [`Level::Warn`].
    pub fn warn(&self, message: &str) {
        self.log(Level::Warn, message);
    }

    /// Log at [`Level::Error`].
    pub fn error(&self, message: &str) {
        self.log(Level::Error, message);
    }
}

static GLOBAL: OnceLock<Logger> = OnceLock::new();

/// Initialize and return the process-wide logger from the environment.
///
/// Idempotent: every caller shares the first logger built. `main` calls this
/// before the poll loop; handlers and push workers call the same entry
/// point.
pub fn init() -> &'static Logger {
    GLOBAL.get_or_init(Logger::from_env)
}
