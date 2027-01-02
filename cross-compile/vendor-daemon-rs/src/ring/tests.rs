//! Ring layout, epoch, write-ordering, overflow, eviction, reset, shutdown,
//! and unlink-on-drop tests.
//!
//! Shared-memory fields are copied into locals before `assert_eq!` so the
//! tests never hold references into the mapping.

use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};

use super::*;

static COUNTER: AtomicU32 = AtomicU32::new(0);

/// A unique temp path per test: the ring file is owned by one `Ring` at a
/// time and tests must not collide with each other or earlier runs.
fn unique_ring_path(tag: &str) -> PathBuf {
    let n = COUNTER.fetch_add(1, Ordering::SeqCst);
    std::env::temp_dir().join(format!(
        "vd-ring-test-{}-{}-{}.shm",
        std::process::id(),
        tag,
        n
    ))
}

fn frame<'a>(data: &'a [u8], ts: u32, seq: u32, ftype: u32, stream: u32) -> RingFrame<'a> {
    RingFrame {
        data,
        timestamp_ms: ts,
        seq_no: seq,
        frame_type: ftype,
        stream_id: stream,
    }
}

/// Read one slot's state by value; packed fields may not be referenced.
fn slot_state(ring: &Ring, index: usize) -> u32 {
    let slot = ring
        .slot(index)
        .unwrap_or_else(|| panic!("slot {index} missing"));
    slot.state
}

#[test]
fn test_layout_constants_match_onvif_rust_client() {
    // Values pinned by onvif-rust/src/hal/anyka/ipc/shm_ring.rs.
    assert_eq!(VD_SHM_PATH, "/tmp/vendor-frame-ring.shm");
    assert_eq!(VD_SHM_MAGIC, 0x5644_4653);
    assert_eq!(VD_SHM_VERSION, 4);
    assert_eq!(VD_SHM_SLOT_COUNT, 8);
    assert_eq!(VD_SHM_SLOT_SIZE, 256 * 1024);
    assert_eq!(VD_SHM_HEADER_SIZE, 64);
    assert_eq!(VD_SHM_SLOT_HDR_SIZE, 64);
    assert_eq!(VD_SHM_SLOT_DATA_SIZE, 262_080);
    assert_eq!(VD_SHM_TOTAL_SIZE, 2_097_216);
    assert_eq!(VD_SHM_TOTAL_SIZE, VD_SHM_HEADER_SIZE + 8 * VD_SHM_SLOT_SIZE);
    // Slot states, ring flags, frame types, stream ids.
    assert_eq!(VD_SLOT_EMPTY, 0);
    assert_eq!(VD_SLOT_WRITING, 1);
    assert_eq!(VD_SLOT_READY, 2);
    assert_eq!(VD_SLOT_READING, 3);
    assert_eq!(VD_FLAG_SHUTDOWN, 1);
    assert_eq!(VD_FLAG_OVERFLOW, 2);
    assert_eq!(VD_FRAME_TYPE_P, 0);
    assert_eq!(VD_FRAME_TYPE_I, 1);
    assert_eq!(VD_FRAME_TYPE_B, 2);
    assert_eq!(VD_FRAME_TYPE_PI, 3);
    assert_eq!(STREAM_MAIN, 0);
    assert_eq!(STREAM_SUB, 1);
    assert_eq!(STREAM_AUDIO, 2);
}

#[test]
fn test_struct_sizes_and_field_offsets_match_c() {
    assert_eq!(std::mem::size_of::<RingHeader>(), 64);
    assert_eq!(std::mem::size_of::<SlotHeader>(), 64);
    // Header field order (C vd_ring_header).
    assert_eq!(std::mem::offset_of!(RingHeader, magic), 0);
    assert_eq!(std::mem::offset_of!(RingHeader, version), 4);
    assert_eq!(std::mem::offset_of!(RingHeader, total_size), 8);
    assert_eq!(std::mem::offset_of!(RingHeader, slot_count), 12);
    assert_eq!(std::mem::offset_of!(RingHeader, slot_data_size), 16);
    assert_eq!(std::mem::offset_of!(RingHeader, write_seq), 20);
    assert_eq!(std::mem::offset_of!(RingHeader, read_seq), 24);
    assert_eq!(std::mem::offset_of!(RingHeader, flags), 28);
    assert_eq!(std::mem::offset_of!(RingHeader, overflow_count), 32);
    assert_eq!(std::mem::offset_of!(RingHeader, eviction_count), 36);
    assert_eq!(std::mem::offset_of!(RingHeader, socket_fallback_count), 40);
    assert_eq!(std::mem::offset_of!(RingHeader, dropped_count), 44);
    assert_eq!(std::mem::offset_of!(RingHeader, epoch), 48);
    // Slot header field order (C vd_slot_header).
    assert_eq!(std::mem::offset_of!(SlotHeader, state), 0);
    assert_eq!(std::mem::offset_of!(SlotHeader, frame_len), 4);
    assert_eq!(std::mem::offset_of!(SlotHeader, timestamp_ms), 8);
    assert_eq!(std::mem::offset_of!(SlotHeader, _ts_pad), 12);
    assert_eq!(std::mem::offset_of!(SlotHeader, seq_no), 16);
    assert_eq!(std::mem::offset_of!(SlotHeader, frame_type), 20);
    assert_eq!(std::mem::offset_of!(SlotHeader, stream_id), 24);
    assert_eq!(std::mem::offset_of!(SlotHeader, checksum), 28);
    assert_eq!(std::mem::offset_of!(SlotHeader, wall_clock_us), 32);
}

#[test]
fn test_create_initializes_header_geometry_and_fresh_epoch() {
    let path = unique_ring_path("create");
    let ring = Ring::create(&path).unwrap_or_else(|e| panic!("create failed: {e}"));
    let hdr = ring.header();
    let (magic, version) = (hdr.magic, hdr.version);
    let (total_size, slot_count, slot_data_size) =
        (hdr.total_size, hdr.slot_count, hdr.slot_data_size);
    let (write_seq, read_seq, flags) = (hdr.write_seq, hdr.read_seq, hdr.flags);
    let counters = (
        hdr.overflow_count,
        hdr.eviction_count,
        hdr.socket_fallback_count,
        hdr.dropped_count,
    );
    let epoch = hdr.epoch;
    assert_eq!(magic, VD_SHM_MAGIC);
    assert_eq!(version, VD_SHM_VERSION);
    assert_eq!(total_size, VD_SHM_TOTAL_SIZE as u32);
    assert_eq!(slot_count, VD_SHM_SLOT_COUNT);
    assert_eq!(slot_data_size, VD_SHM_SLOT_DATA_SIZE as u32);
    assert_eq!(write_seq, 0);
    assert_eq!(read_seq, 0);
    assert_eq!(flags, 0);
    assert_eq!(counters, (0, 0, 0, 0));
    assert_ne!(epoch, 0, "epoch must be non-zero (0 means detached)");
    assert_eq!(ring.epoch(), epoch);
    // File is created at the exact total size.
    let meta = std::fs::metadata(&path).unwrap();
    assert_eq!(meta.len(), VD_SHM_TOTAL_SIZE as u64);
    // All slots start EMPTY.
    for i in 0..VD_SHM_SLOT_COUNT as usize {
        assert_eq!(
            slot_state(&ring, i),
            VD_SLOT_EMPTY,
            "slot {i} must start EMPTY"
        );
    }
    assert!(ring.slot(VD_SHM_SLOT_COUNT as usize).is_none());
    drop(ring);
    assert!(!path.exists(), "Drop must unlink the ring file");
}

#[test]
fn test_recreate_same_path_gets_a_different_epoch() {
    let path = unique_ring_path("epoch");
    let first = Ring::create(&path).unwrap();
    let epoch1 = first.epoch();
    assert_ne!(epoch1, 0);
    drop(first);
    let second = Ring::create(&path).unwrap();
    let epoch2 = second.epoch();
    assert_ne!(epoch2, 0);
    assert_ne!(epoch1, epoch2, "recreated ring must carry a fresh epoch");
    drop(second);
}

#[test]
fn test_write_slot_readback_and_sequence_ordering() {
    let path = unique_ring_path("write");
    let mut ring = Ring::create(&path).unwrap();
    let payload = vec![0xABu8; 1024];
    let slot = ring
        .write(&frame(&payload, 42, 7, VD_FRAME_TYPE_I, STREAM_SUB))
        .unwrap();
    assert_eq!(slot, 0, "first frame lands in slot 0");
    let hdr = ring.header();
    assert_eq!(hdr.write_seq, 1);
    assert_eq!(hdr.read_seq, 0);
    let meta = ring.slot(0).unwrap();
    let (state, frame_len, timestamp_ms, seq_no) =
        (meta.state, meta.frame_len, meta.timestamp_ms, meta.seq_no);
    let (frame_type, stream_id, checksum, wall_clock_us) = (
        meta.frame_type,
        meta.stream_id,
        meta.checksum,
        meta.wall_clock_us,
    );
    assert_eq!(state, VD_SLOT_READY);
    assert_eq!(frame_len, 1024);
    assert_eq!(timestamp_ms, 42);
    assert_eq!(seq_no, 7);
    assert_eq!(frame_type, VD_FRAME_TYPE_I);
    assert_eq!(stream_id, STREAM_SUB);
    assert_eq!(checksum, 0);
    assert_ne!(wall_clock_us, 0, "wall_clock_us must be stamped");
    // Second write advances to slot 1 and write_seq.
    let slot = ring
        .write(&frame(&payload, 100, 8, VD_FRAME_TYPE_P, STREAM_MAIN))
        .unwrap();
    assert_eq!(slot, 1);
    assert_eq!(ring.header().write_seq, 2);
    // Slots advance modulo the slot count.
    for seq in 2..8u32 {
        let s = ring
            .write(&frame(&payload, seq, seq, VD_FRAME_TYPE_P, STREAM_MAIN))
            .unwrap();
        assert_eq!(s as u32, seq);
    }
    let hdr = ring.header();
    assert_eq!(hdr.write_seq, 8);
    // With all 8 slots unconsumed the ring is full: the ninth write is
    // rejected (C semantics); wrap-around needs consumption first.
    assert_eq!(
        ring.write(&frame(&payload, 8, 8, VD_FRAME_TYPE_P, STREAM_MAIN)),
        Err(RingWriteError::Full)
    );
    // Slot 0 holds the I-frame (never evictable); the oldest P is slot 1.
    // C semantics: read_seq advances past the skipped I-frame too, so the
    // next write lands on slot 0 (write_seq % 8) over it.
    assert_eq!(ring.evict_oldest_pframe(), Some(1));
    let s = ring
        .write(&frame(&payload, 8, 8, VD_FRAME_TYPE_P, STREAM_MAIN))
        .unwrap();
    assert_eq!(s, 0, "write wraps back to slot 0 (write_seq % slot_count)");
    drop(ring);
}

#[test]
fn test_write_boundary_size_ok_and_one_over_rejected() {
    let path = unique_ring_path("size");
    let mut ring = Ring::create(&path).unwrap();
    let max = vec![0u8; VD_SHM_SLOT_DATA_SIZE];
    assert!(
        ring.write(&frame(&max, 0, 0, VD_FRAME_TYPE_P, STREAM_MAIN))
            .is_ok()
    );
    let too_big = vec![0u8; VD_SHM_SLOT_DATA_SIZE + 1];
    assert_eq!(
        ring.write(&frame(&too_big, 0, 1, VD_FRAME_TYPE_P, STREAM_MAIN)),
        Err(RingWriteError::TooLarge)
    );
    drop(ring);
}

#[test]
fn test_full_ring_sets_overflow_flag_and_refuses() {
    let path = unique_ring_path("full");
    let mut ring = Ring::create(&path).unwrap();
    let payload = vec![1u8; 64];
    for seq in 0..VD_SHM_SLOT_COUNT {
        ring.write(&frame(&payload, seq, seq, VD_FRAME_TYPE_P, STREAM_MAIN))
            .unwrap();
    }
    let err = ring.write(&frame(&payload, 9, 9, VD_FRAME_TYPE_P, STREAM_MAIN));
    assert_eq!(err, Err(RingWriteError::Full));
    let hdr = ring.header();
    assert_ne!(hdr.flags & VD_FLAG_OVERFLOW, 0, "OVERFLOW flag must be set");
    // The rejected frame did not move write_seq.
    let hdr = ring.header();
    assert_eq!(hdr.write_seq, VD_SHM_SLOT_COUNT);
    drop(ring);
}

#[test]
fn test_shutdown_refuses_write_too_large_is_checked_first() {
    let path = unique_ring_path("shutdown");
    let mut ring = Ring::create(&path).unwrap();
    assert!(!ring.is_shutdown());
    ring.shutdown();
    assert!(ring.is_shutdown());
    let hdr = ring.header();
    assert_ne!(hdr.flags & VD_FLAG_SHUTDOWN, 0);
    let payload = vec![1u8; 8];
    assert_eq!(
        ring.write(&frame(&payload, 0, 0, VD_FRAME_TYPE_P, STREAM_MAIN)),
        Err(RingWriteError::Shutdown)
    );
    // C checks the size guard before the shutdown flag, so TooLarge wins.
    let too_big = vec![0u8; VD_SHM_SLOT_DATA_SIZE + 1];
    assert_eq!(
        ring.write(&frame(&too_big, 0, 0, VD_FRAME_TYPE_P, STREAM_MAIN)),
        Err(RingWriteError::TooLarge)
    );
    drop(ring);
}

#[test]
fn test_evict_oldest_pframe_skips_i_and_b_and_advances_read_seq() {
    let path = unique_ring_path("evict");
    let mut ring = Ring::create(&path).unwrap();
    let payload = vec![2u8; 32];
    // Slots: 0=P(seq0), 1=I(seq1), 2=B(seq2), 3=Pi(seq3), 4=P(seq4).
    ring.write(&frame(&payload, 0, 0, VD_FRAME_TYPE_P, STREAM_MAIN))
        .unwrap();
    ring.write(&frame(&payload, 1, 1, VD_FRAME_TYPE_I, STREAM_MAIN))
        .unwrap();
    ring.write(&frame(&payload, 2, 2, VD_FRAME_TYPE_B, STREAM_MAIN))
        .unwrap();
    ring.write(&frame(&payload, 3, 3, VD_FRAME_TYPE_PI, STREAM_MAIN))
        .unwrap();
    ring.write(&frame(&payload, 4, 4, VD_FRAME_TYPE_P, STREAM_MAIN))
        .unwrap();
    // Oldest evictable is slot 0 (P), not the I or B.
    assert_eq!(ring.evict_oldest_pframe(), Some(0));
    assert_eq!(slot_state(&ring, 0), VD_SLOT_EMPTY);
    assert_eq!(ring.header().read_seq, 1);
    // Next oldest P/Pi is slot 3 (Pi); slot 1 (I) and 2 (B) are skipped.
    assert_eq!(ring.evict_oldest_pframe(), Some(3));
    assert_eq!(slot_state(&ring, 3), VD_SLOT_EMPTY);
    assert_eq!(ring.header().read_seq, 2);
    // Slot 1 (I) and 2 (B) survive; slot 4 (P) is still evictable.
    assert_eq!(slot_state(&ring, 1), VD_SLOT_READY);
    assert_eq!(slot_state(&ring, 2), VD_SLOT_READY);
    assert_eq!(ring.evict_oldest_pframe(), Some(4));
    // Only I and B remain in [read_seq, write_seq): nothing evictable.
    assert_eq!(ring.evict_oldest_pframe(), None);
    drop(ring);
}

#[test]
fn test_reset_preserves_epoch_geometry_and_clears_state() {
    let path = unique_ring_path("reset");
    let mut ring = Ring::create(&path).unwrap();
    let epoch = ring.epoch();
    let payload = vec![3u8; 16];
    for seq in 0..VD_SHM_SLOT_COUNT {
        ring.write(&frame(&payload, seq, seq, VD_FRAME_TYPE_P, STREAM_MAIN))
            .unwrap();
    }
    // Force the overflow flag and bump read_seq via an eviction.
    assert_eq!(
        ring.write(&frame(&payload, 9, 9, VD_FRAME_TYPE_P, STREAM_MAIN)),
        Err(RingWriteError::Full)
    );
    let hdr = ring.header();
    assert_ne!(hdr.flags & VD_FLAG_OVERFLOW, 0);
    ring.evict_oldest_pframe();
    ring.reset();
    let hdr = ring.header();
    let (write_seq, read_seq, flags) = (hdr.write_seq, hdr.read_seq, hdr.flags);
    let counters = (
        hdr.overflow_count,
        hdr.eviction_count,
        hdr.socket_fallback_count,
        hdr.dropped_count,
    );
    let geometry = (
        hdr.magic,
        hdr.version,
        hdr.total_size,
        hdr.slot_count,
        hdr.slot_data_size,
        hdr.epoch,
    );
    assert_eq!(write_seq, 0);
    assert_eq!(read_seq, 0);
    assert_eq!(flags, 0);
    assert_eq!(counters, (0, 0, 0, 0));
    // Geometry and epoch survive the reset.
    assert_eq!(
        geometry,
        (
            VD_SHM_MAGIC,
            VD_SHM_VERSION,
            VD_SHM_TOTAL_SIZE as u32,
            VD_SHM_SLOT_COUNT,
            VD_SHM_SLOT_DATA_SIZE as u32,
            epoch
        )
    );
    for i in 0..VD_SHM_SLOT_COUNT as usize {
        assert_eq!(slot_state(&ring, i), VD_SLOT_EMPTY);
    }
    // Writes work again after reset.
    assert!(
        ring.write(&frame(&payload, 0, 0, VD_FRAME_TYPE_P, STREAM_MAIN))
            .is_ok()
    );
    drop(ring);
}

#[test]
fn test_ring_is_send() {
    fn assert_send<T: Send>() {}
    assert_send::<Ring>();
}

#[test]
fn test_fallback_epoch_changes_low_token_bits() {
    let a = fallback_epoch(100, 1_798_848_000_000_000_000);
    let b = fallback_epoch(101, 1_798_848_001_000_000_000);
    assert_ne!(a, 0);
    assert_ne!(b, 0);
    assert_ne!(
        a & 0xFFFF,
        b & 0xFFFF,
        "the object-token epoch low 16 bits must vary across restarts"
    );
}

#[test]
fn test_second_live_ring_on_same_path_is_rejected() {
    let path = unique_ring_path("busy");
    let first = Ring::create(&path).unwrap_or_else(|e| panic!("first create: {e}"));
    assert!(matches!(Ring::create(&path), Err(RingError::AlreadyOpen)));
    drop(first);
    let second = Ring::create(&path).unwrap_or_else(|e| panic!("second create: {e}"));
    drop(second);
}

#[test]
fn test_write_refuses_to_overwrite_leased_destination_slot() {
    let path = unique_ring_path("leased");
    let mut ring = Ring::create(&path).unwrap_or_else(|e| panic!("create: {e}"));
    let payload = vec![0x5Au8; 32];
    for seq in 0..VD_SHM_SLOT_COUNT {
        ring.write(&frame(&payload, seq, seq, VD_FRAME_TYPE_P, STREAM_MAIN))
            .unwrap();
    }
    // Slot 0 is leased by the consumer; eviction skips it and frees slot 1,
    // advancing read_seq while the next write still targets slot 0.
    ring.set_slot_state_for_test(0, VD_SLOT_READING);
    assert_eq!(ring.evict_oldest_pframe(), Some(1));
    assert_eq!(ring.header().read_seq, 1);
    assert_eq!(
        ring.write(&frame(&payload, 8, 8, VD_FRAME_TYPE_P, STREAM_MAIN)),
        Err(RingWriteError::Full)
    );
    assert_eq!(ring.header().write_seq, VD_SHM_SLOT_COUNT);
    assert_eq!(ring.slot(0).unwrap().state, VD_SLOT_READING);
    // Consumer release makes the destination writable again.
    ring.set_slot_state_for_test(0, VD_SLOT_EMPTY);
    assert_eq!(
        ring.write(&frame(&payload, 8, 8, VD_FRAME_TYPE_P, STREAM_MAIN)),
        Ok(0)
    );
}

#[test]
fn test_evict_scans_wrapping_sequence_distance() {
    let path = unique_ring_path("evict-wrap");
    let mut ring = Ring::create(&path).unwrap_or_else(|e| panic!("create: {e}"));
    let payload = vec![0x33u8; 16];
    for seq in 0..VD_SHM_SLOT_COUNT {
        ring.write(&frame(&payload, seq, seq, VD_FRAME_TYPE_P, STREAM_MAIN))
            .unwrap();
    }
    // Full ring with the sequence counters wrapped: write_seq = 0 and
    // read_seq = u32::MAX - 7 describes the same eight unconsumed frames.
    ring.set_sequences_for_test(0, u32::MAX - 7);
    assert_eq!(ring.evict_oldest_pframe(), Some(0));
    assert_eq!(ring.header().read_seq, u32::MAX - 6);
}

#[test]
fn test_note_overflow_increments_the_header_counter() {
    let path = unique_ring_path("note-overflow");
    let mut ring = Ring::create(&path).unwrap();
    assert_eq!(ring.header().overflow_count, 0);
    ring.note_overflow();
    ring.note_overflow();
    ring.note_overflow();
    assert_eq!(ring.header().overflow_count, 3);
    // The other counters stay untouched.
    let hdr = ring.header();
    assert_eq!(hdr.eviction_count, 0);
    assert_eq!(hdr.dropped_count, 0);
}

#[test]
fn test_note_eviction_and_dropped_increment_their_counters() {
    let path = unique_ring_path("note-evict-drop");
    let mut ring = Ring::create(&path).unwrap();
    ring.note_eviction();
    ring.note_dropped();
    ring.note_dropped();
    let hdr = ring.header();
    assert_eq!(hdr.overflow_count, 0);
    assert_eq!(hdr.eviction_count, 1);
    assert_eq!(hdr.dropped_count, 2);
}

#[test]
fn test_note_counters_are_cleared_by_reset() {
    let path = unique_ring_path("note-reset");
    let mut ring = Ring::create(&path).unwrap();
    ring.note_overflow();
    ring.note_eviction();
    ring.note_dropped();
    assert_eq!(ring.header().overflow_count, 1);
    ring.reset();
    let hdr = ring.header();
    assert_eq!(hdr.overflow_count, 0);
    assert_eq!(hdr.eviction_count, 0);
    assert_eq!(hdr.dropped_count, 0);
}
