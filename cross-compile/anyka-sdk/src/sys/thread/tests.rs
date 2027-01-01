use std::thread;

use super::*;

#[test]
fn test_spawn_worker_returns_joined_value() {
    let handle = spawn_worker("test-worker", || 42).expect("spawn worker");
    assert_eq!(handle.join().expect("join worker"), 42);
}

#[test]
fn test_spawn_worker_names_thread_even_without_priority() {
    let handle = spawn_worker("test-worker", || {
        (thread::current().name().map(str::to_owned), 42)
    })
    .expect("spawn worker");
    let (name, value) = handle.join().expect("join worker");
    assert_eq!(value, 42);
    assert_eq!(name.as_deref(), Some("test-worker"));
}

#[test]
fn test_encoder_settings_match_vendor_defaults() {
    assert_eq!(ENCODER_STACK_SIZE, 200 * 1024);
    assert_eq!(ENCODER_PRIORITY, 90);
    let _ = set_current_priority();
}
