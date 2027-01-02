//! Logging tests: level/path resolution, line formatting, and file behavior.

use std::sync::atomic::{AtomicU32, Ordering};

use super::*;
use crate::sys::LocalTime;

static COUNTER: AtomicU32 = AtomicU32::new(0);

/// Unique log path so tests never collide with each other or old runs.
fn unique_log_path() -> PathBuf {
    let n = COUNTER.fetch_add(1, Ordering::SeqCst);
    std::env::temp_dir().join(format!("vd-logging-test-{}-{}.log", std::process::id(), n))
}

#[test]
fn test_level_parse_matches_c_names_case_insensitively() {
    assert_eq!(Level::parse("trace"), Some(Level::Trace));
    assert_eq!(Level::parse("DEBUG"), Some(Level::Debug));
    assert_eq!(Level::parse("Info"), Some(Level::Info));
    assert_eq!(Level::parse("WARN"), Some(Level::Warn));
    assert_eq!(Level::parse("error"), Some(Level::Error));
    assert_eq!(Level::parse("fatal"), None);
    assert_eq!(Level::parse(""), None);
    assert_eq!(Level::parse("nonsense"), None);
}

#[test]
fn test_level_ordering_matches_c_severity_order() {
    assert!(Level::Trace < Level::Debug);
    assert!(Level::Debug < Level::Info);
    assert!(Level::Info < Level::Warn);
    assert!(Level::Warn < Level::Error);
}

#[test]
fn test_level_from_defaults_to_info_like_c_resolve_log_level() {
    assert_eq!(level_from(None), Level::Info);
    assert_eq!(level_from(Some("")), Level::Info);
    assert_eq!(level_from(Some("fatal")), Level::Info);
    assert_eq!(level_from(Some("WARN")), Level::Warn);
}

#[test]
fn test_log_path_from_env_with_c_default() {
    assert_eq!(log_path_from(None), PathBuf::from(DEFAULT_LOG_FILE));
    assert_eq!(log_path_from(Some("")), PathBuf::from(DEFAULT_LOG_FILE));
    assert_eq!(
        log_path_from(Some("/tmp/custom.log")),
        PathBuf::from("/tmp/custom.log")
    );
}

#[test]
fn test_format_line_exact_bytes_with_and_without_time() {
    let time = LocalTime {
        year: 2027,
        month: 1,
        day: 2,
        hour: 17,
        minute: 43,
        second: 7,
    };
    assert_eq!(
        format_line(Level::Info, "hello", Some(&time)),
        "2027-01-02 17:43:07 INFO  hello\n"
    );
    assert_eq!(
        format_line(Level::Trace, "x", Some(&time)),
        "2027-01-02 17:43:07 TRACE x\n"
    );
    assert_eq!(
        format_line(Level::Debug, "x", Some(&time)),
        "2027-01-02 17:43:07 DEBUG x\n"
    );
    assert_eq!(
        format_line(Level::Warn, "x", Some(&time)),
        "2027-01-02 17:43:07 WARN  x\n"
    );
    assert_eq!(
        format_line(Level::Error, "x", Some(&time)),
        "2027-01-02 17:43:07 ERROR x\n"
    );
    // Without a clock the line is just the padded level and the message.
    assert_eq!(format_line(Level::Info, "hello", None), "INFO  hello\n");
}

#[test]
fn test_logger_appends_and_filters_by_level() {
    let path = unique_log_path();
    let logger = Logger::new(Level::Info, path.clone());
    logger.info("first");
    logger.debug("filtered");
    drop(logger);
    // A second logger appends to the same file (append mode).
    let logger = Logger::new(Level::Warn, path.clone());
    logger.error("second");
    logger.warn("third");
    logger.info("filtered again");
    drop(logger);

    let content = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("read log: {e}"));
    let lines: Vec<&str> = content.lines().collect();
    assert_eq!(lines.len(), 3);
    assert!(lines[0].ends_with("INFO  first"), "{}", lines[0]);
    assert!(lines[1].ends_with("ERROR second"), "{}", lines[1]);
    assert!(lines[2].ends_with("WARN  third"), "{}", lines[2]);
}

#[test]
fn test_logger_falls_back_to_stderr_when_file_cannot_open() {
    // A path whose parent directory does not exist cannot be opened; the
    // logger must still work (stderr fallback) instead of panicking.
    let path = std::env::temp_dir().join("vd-logging-missing-dir-42/vd.log");
    let logger = Logger::new(Level::Trace, path.clone());
    logger.info("fallback works");
    assert!(!path.exists());
}
