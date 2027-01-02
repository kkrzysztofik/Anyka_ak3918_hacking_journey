//! Token packing, validation order, slot reuse, and generation-bump tests
//! mirroring the C `globals.c` object registry.

use super::*;

fn table() -> ObjectTable<u32> {
    ObjectTable::new(0x0000_1234)
}

#[test]
fn test_object_kind_values_match_c() {
    assert_eq!(ObjectKind::Vi as u8, 1);
    assert_eq!(ObjectKind::Venc as u8, 2);
    assert_eq!(ObjectKind::Ai as u8, 3);
    assert_eq!(ObjectKind::Aenc as u8, 4);
    assert_eq!(ObjectKind::Stream as u8, 5);
}

#[test]
fn test_token_field_packing() {
    // kind bits 3..0, slot bits 9..4, generation bits 15..10, epoch bits 31..16.
    let mut t = table();
    let token = t.register(ObjectKind::Venc, 0xCAFE).unwrap();
    // Upper 32 bits must be zero.
    assert_eq!(token >> 32, 0);
    let t32 = token as u32;
    assert_eq!(t32 & VD_TOK_KIND_MASK, ObjectKind::Venc as u32);
    assert_eq!(
        (t32 >> VD_TOK_INDEX_SHIFT) & VD_TOK_INDEX_MASK,
        0,
        "first alloc uses slot 0"
    );
    // Generation is bumped on allocation: first use of slot 0 makes gen 1.
    assert_eq!((t32 >> VD_TOK_GEN_SHIFT) & VD_TOK_GEN_MASK, 1);
    // Epoch is stored truncated to the low 16 bits.
    assert_eq!((t32 >> VD_TOK_EPOCH_SHIFT) & VD_TOK_EPOCH_MASK, 0x1234);
}

#[test]
fn test_epoch_truncated_to_low_16_bits() {
    let mut t = ObjectTable::new(0x2345_6789);
    let token = t.register(ObjectKind::Vi, 1).unwrap();
    let epoch_field = (token as u32 >> VD_TOK_EPOCH_SHIFT) & VD_TOK_EPOCH_MASK;
    assert_eq!(epoch_field, 0x6789);
}

#[test]
fn test_resolve_success_returns_registered_value() {
    let mut t = table();
    let token = t.register(ObjectKind::Ai, 99).unwrap();
    let value = t.resolve(token, ObjectKind::Ai).unwrap();
    assert_eq!(*value, 99);
}

#[test]
fn test_resolve_rejects_wrong_kind() {
    let mut t = table();
    let token = t.register(ObjectKind::Aenc, 7).unwrap();
    assert_eq!(
        t.resolve(token, ObjectKind::Vi),
        Err(ObjectError::KindMismatch)
    );
}

#[test]
fn test_resolve_rejects_tampered_kind_against_live_slot() {
    let mut t = table();
    let token = t.register(ObjectKind::Vi, 7).unwrap();
    let tampered = (token & !u64::from(VD_TOK_KIND_MASK)) | u64::from(ObjectKind::Venc as u32);
    // The token's kind nibble now matches Venc, but the live slot is still Vi.
    assert_eq!(
        t.resolve(tampered, ObjectKind::Venc),
        Err(ObjectError::KindMismatch)
    );
    assert_eq!(*t.resolve(token, ObjectKind::Vi).unwrap(), 7);
}

#[test]
fn test_resolve_rejects_stale_epoch() {
    let mut old = table();
    let token = old.register(ObjectKind::Vi, 1).unwrap();
    // A table from a different daemon generation rejects the token before
    // touching slots (the epoch check precedes the slot checks, as in C).
    let mut fresh: ObjectTable<u32> = ObjectTable::new(0x0000_9999);
    assert_eq!(
        fresh.resolve(token, ObjectKind::Vi),
        Err(ObjectError::StaleEpoch)
    );
}

#[test]
fn test_resolve_rejects_free_slot() {
    let mut t = table();
    let token = t.register(ObjectKind::Vi, 5).unwrap();
    assert_eq!(t.unregister(token, ObjectKind::Vi), Some(5));
    // Slot 0 is free again; the old token must not resolve.
    assert_eq!(t.resolve(token, ObjectKind::Vi), Err(ObjectError::SlotFree));
}

#[test]
fn test_resolve_rejects_stale_generation_after_reuse() {
    let mut t = table();
    let first = t.register(ObjectKind::Vi, 1).unwrap();
    t.unregister(first, ObjectKind::Vi);
    // Reusing slot 0 bumps the stored generation, so the old token is stale.
    let second = t.register(ObjectKind::Vi, 2).unwrap();
    assert_ne!(first, second);
    assert_eq!(
        t.resolve(first, ObjectKind::Vi),
        Err(ObjectError::StaleGeneration)
    );
    // The fresh token resolves.
    assert_eq!(*t.resolve(second, ObjectKind::Vi).unwrap(), 2);
}

#[test]
fn test_resolve_ignores_high_32_bits() {
    let mut t = table();
    let token = t.register(ObjectKind::Stream, 42).unwrap();
    let polluted = token | ((0xDEAD_BEEFu64) << 32);
    assert_eq!(*t.resolve(polluted, ObjectKind::Stream).unwrap(), 42);
}

#[test]
fn test_table_full_at_64_slots() {
    let mut t = table();
    for i in 0..VD_OBJ_SLOTS as u64 {
        t.register(ObjectKind::Vi, i as u32).unwrap();
    }
    assert_eq!(t.register(ObjectKind::Vi, 999), Err(ObjectError::Full));
}

#[test]
fn test_unregister_frees_and_next_register_reuses_first_free() {
    let mut t = table();
    let a = t.register(ObjectKind::Vi, 1).unwrap();
    let b = t.register(ObjectKind::Venc, 2).unwrap();
    // Free slot 0; slot 1 stays live.
    assert_eq!(t.unregister(a, ObjectKind::Vi), Some(1));
    let c = t.register(ObjectKind::Ai, 3).unwrap();
    // First-free allocation reuses slot 0 with a bumped generation.
    assert_eq!((c as u32 >> VD_TOK_INDEX_SHIFT) & VD_TOK_INDEX_MASK, 0);
    assert_eq!((c as u32 >> VD_TOK_GEN_SHIFT) & VD_TOK_GEN_MASK, 2);
    // Slot 1 (token b) still resolves.
    assert_eq!(*t.resolve(b, ObjectKind::Venc).unwrap(), 2);
}

#[test]
fn test_unregister_stale_or_mismatched_is_ignored() {
    let mut t = table();
    let token = t.register(ObjectKind::Vi, 1).unwrap();
    // Wrong kind: ignored, slot stays live.
    assert_eq!(t.unregister(token, ObjectKind::Venc), None);
    // Stale epoch: ignored.
    let mut fresh: ObjectTable<u32> = ObjectTable::new(0x0000_9999);
    assert_eq!(fresh.unregister(token, ObjectKind::Vi), None);
    // Free slot: ignored.
    t.unregister(token, ObjectKind::Vi);
    assert_eq!(t.unregister(token, ObjectKind::Vi), None);
}

#[test]
fn test_generation_wraps_within_u16_and_token_uses_low_6_bits() {
    // The stored generation is u16; the token only carries its low 6 bits,
    // exactly like C. Reuse the slot through generation 64: the token field
    // must wrap to zero without spilling into the epoch field.
    let mut t = table();
    let mut token = 0;
    for value in 0..64 {
        token = t.register(ObjectKind::Vi, value).unwrap();
        assert_eq!(
            (token as u32 >> VD_TOK_EPOCH_SHIFT) & VD_TOK_EPOCH_MASK,
            0x1234
        );
        if value + 1 < 64 {
            assert_eq!(t.unregister(token, ObjectKind::Vi), Some(value));
        }
    }
    assert_eq!((token as u32 >> VD_TOK_GEN_SHIFT) & VD_TOK_GEN_MASK, 0);
    assert_eq!(
        (token as u32 >> VD_TOK_EPOCH_SHIFT) & VD_TOK_EPOCH_MASK,
        0x1234
    );
    assert_eq!(*t.resolve(token, ObjectKind::Vi).unwrap(), 63);

    // A stored u16::MAX generation wraps to zero on the next allocation.
    let mut wrapped = table();
    wrapped.slots[0].slot_gen = u16::MAX;
    let token = wrapped.register(ObjectKind::Vi, 5).unwrap();
    assert_eq!((token as u32 >> VD_TOK_GEN_SHIFT) & VD_TOK_GEN_MASK, 0);
    assert_eq!(
        (token as u32 >> VD_TOK_EPOCH_SHIFT) & VD_TOK_EPOCH_MASK,
        0x1234
    );
    assert_eq!(*wrapped.resolve(token, ObjectKind::Vi).unwrap(), 5);
}
