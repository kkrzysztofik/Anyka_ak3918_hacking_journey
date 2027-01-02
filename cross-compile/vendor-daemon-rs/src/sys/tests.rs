//! Tests for the sys wrappers: local-time helper and shutdown-signal wiring.

use std::sync::atomic::Ordering;

use super::signals;

#[test]
fn test_local_time_returns_plausible_broken_down_values() {
    let time = super::local_time().expect("local time");
    assert!(time.year >= 2024, "year {}", time.year);
    assert!((1..=12).contains(&time.month), "month {}", time.month);
    assert!((1..=31).contains(&time.day), "day {}", time.day);
    assert!(time.hour <= 23, "hour {}", time.hour);
    assert!(time.minute <= 59, "minute {}", time.minute);
    assert!(time.second <= 60, "second {}", time.second);
}

#[test]
fn test_signals_first_signal_sets_flag_and_flag_is_stable() {
    signals::install();
    signals::reset_for_test();
    let flag = signals::shutdown_flag();
    assert!(!flag.load(Ordering::Relaxed));
    // Only this test raises a signal: a second SIGINT would exit the process
    // (the handler's escape hatch), so the flag is checked exactly once here.
    signals::raise_for_test(libc::SIGINT).expect("raise SIGINT");
    assert!(flag.load(Ordering::Relaxed));
    // The flag is the same static on every call.
    assert!(std::ptr::eq(flag, signals::shutdown_flag()));
    signals::reset_for_test();
}
