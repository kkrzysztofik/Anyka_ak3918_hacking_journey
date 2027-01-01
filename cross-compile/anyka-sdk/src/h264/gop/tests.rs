use super::*;

#[test]
fn test_gop_starts_intra_and_advances_phase() {
    let mut gop = Gop::new(3);
    assert!(gop.is_intra());
    assert!(!gop.forced());
    gop.advance(true);
    assert_eq!(gop.since_idr, 1);
    assert!(!gop.is_intra());
    gop.advance(false);
    assert_eq!(gop.since_idr, 2);
    assert!(!gop.is_intra());
    gop.advance(false);
    assert_eq!(gop.since_idr, 3);
    assert!(gop.is_intra());
    gop.advance(true);
    assert_eq!(gop.since_idr, 1);
    assert!(!gop.is_intra());
}

#[test]
fn test_gop_force_is_independent_of_phase() {
    let mut gop = Gop::new(50);
    gop.advance(true);
    let before = gop.since_idr;
    assert!(!gop.is_intra());
    gop.request_intra();
    assert_eq!(gop.since_idr, before);
    assert!(!gop.is_intra());
    assert!(gop.forced());
    gop.forced_done();
    assert!(!gop.forced());
    assert_eq!(gop.since_idr, before);
    assert!(!gop.is_intra());
}

#[test]
fn test_gop_restart_forces_intra_without_clearing_force() {
    let mut gop = Gop::new(10);
    gop.advance(true);
    gop.advance(false);
    assert_eq!(gop.since_idr, 2);
    gop.request_intra();
    gop.restart();
    assert_eq!(gop.since_idr, 0);
    assert!(gop.is_intra());
    assert!(gop.forced());
}

#[test]
fn test_gop_size_one_codes_every_frame_intra() {
    let mut gop = Gop::new(1);
    assert!(gop.is_intra());
    gop.advance(true);
    assert_eq!(gop.since_idr, 1);
    assert!(gop.is_intra());
    gop.advance(false);
    assert_eq!(gop.since_idr, 2);
    assert!(gop.is_intra());
}
