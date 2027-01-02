//! 32-bit object handle-token table, ported from the C `globals.c` registry.
//!
//! A token names a live SDK object by kind, slot index, slot generation, and
//! daemon epoch, all packed into the low 32 bits of a `u64`:
//!
//! ```text
//!  bits  3..0  kind
//!  bits  9..4  slot index
//!  bits 15..10 slot generation (low 6 bits of the stored u16)
//!  bits 31..16 daemon epoch (low 16 bits)
//! ```
//!
//! The generation is bumped on every *allocation* of a slot, so a token from
//! a previous occupant stops matching the moment the slot is reused, even
//! within the same daemon generation.

#[cfg(test)]
mod tests;

/// Number of object slots (fits the 6-bit token index field).
pub const VD_OBJ_SLOTS: usize = 64;

/// Kind field mask (bits 3..0).
pub const VD_TOK_KIND_MASK: u32 = 0x0F;
/// Slot-index field shift (bits 9..4).
pub const VD_TOK_INDEX_SHIFT: u32 = 4;
/// Slot-index field mask (6 bits).
pub const VD_TOK_INDEX_MASK: u32 = 0x3F;
/// Generation field shift (bits 15..10).
pub const VD_TOK_GEN_SHIFT: u32 = 10;
/// Generation field mask (6 bits of the stored u16).
pub const VD_TOK_GEN_MASK: u32 = 0x3F;
/// Epoch field shift (bits 31..16).
pub const VD_TOK_EPOCH_SHIFT: u32 = 16;
/// Epoch field mask (16 bits).
pub const VD_TOK_EPOCH_MASK: u32 = 0xFFFF;

/// Object kind tag stored in the token's low nibble.
#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ObjectKind {
    /// Video input device.
    Vi = 1,
    /// Video encoder channel.
    Venc = 2,
    /// Audio input device.
    Ai = 3,
    /// Audio encoder.
    Aenc = 4,
    /// Streaming handle.
    Stream = 5,
}

/// Why a token operation failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum ObjectError {
    /// All `VD_OBJ_SLOTS` slots are live.
    #[error("object table full")]
    Full,
    /// The token names a different kind than the command expects.
    #[error("token kind mismatch")]
    KindMismatch,
    /// The token is from a previous daemon generation.
    #[error("token epoch is stale")]
    StaleEpoch,
    /// The token names an index outside the table (cannot occur with the
    /// 6-bit index field while `VD_OBJ_SLOTS <= 64`; kept for API parity).
    #[error("token names an invalid slot")]
    InvalidSlot,
    /// The named slot is not currently live.
    #[error("token names a free slot")]
    SlotFree,
    /// The slot was reused since the token was issued.
    #[error("token generation is stale")]
    StaleGeneration,
}

#[derive(Debug)]
struct Slot<T> {
    /// Whether the slot currently holds a live object.
    live: bool,
    /// Kind recorded at the last allocation (kept for diagnostics).
    kind: ObjectKind,
    /// Bumped on every allocation; the token carries its low 6 bits.
    slot_gen: u16,
    /// The registered value; `None` exactly when the slot is free.
    value: Option<T>,
}

/// A fixed-size table of live objects addressed by 32-bit tokens.
pub struct ObjectTable<T> {
    slots: Vec<Slot<T>>,
    /// Daemon epoch truncated to the low 16 bits.
    epoch16: u16,
}

impl<T> ObjectTable<T> {
    /// Create an empty table stamped with `epoch` (low 16 bits used).
    pub fn new(epoch: u32) -> Self {
        Self {
            slots: (0..VD_OBJ_SLOTS)
                .map(|_| Slot {
                    live: false,
                    kind: ObjectKind::Vi,
                    slot_gen: 0,
                    value: None,
                })
                .collect(),
            epoch16: epoch as u16,
        }
    }

    /// Register `value` in the first free slot; returns its token (upper 32
    /// bits zero). Fails with `Full` when every slot is live.
    pub fn register(&mut self, kind: ObjectKind, value: T) -> Result<u64, ObjectError> {
        for (index, slot) in self.slots.iter_mut().enumerate() {
            if slot.live {
                continue;
            }
            // Bump on allocation, not on release: a token from the slot's
            // previous occupant must stop matching the moment the slot is
            // reused, even within the same daemon generation.
            slot.slot_gen = slot.slot_gen.wrapping_add(1);
            slot.kind = kind;
            slot.value = Some(value);
            slot.live = true;
            let token = (kind as u32 & VD_TOK_KIND_MASK)
                | ((index as u32 & VD_TOK_INDEX_MASK) << VD_TOK_INDEX_SHIFT)
                | ((slot.slot_gen as u32 & VD_TOK_GEN_MASK) << VD_TOK_GEN_SHIFT)
                | ((self.epoch16 as u32) << VD_TOK_EPOCH_SHIFT);
            return Ok(token as u64);
        }
        Err(ObjectError::Full)
    }

    /// Validate a token (kind, epoch, live slot, generation — in that order)
    /// and yield the registered value. The token is truncated to its low 32
    /// bits, so callers may pass the full `u64` unchanged.
    pub fn resolve(&mut self, token: u64, expected: ObjectKind) -> Result<&mut T, ObjectError> {
        let index = self.validate(token, expected)?;
        let slot = &mut self.slots[index];
        // `validate` proved the slot is live, hence the value is `Some`.
        match slot.value.as_mut() {
            Some(value) => Ok(value),
            None => Err(ObjectError::SlotFree),
        }
    }

    /// Remove and return the value named by a valid token. Stale or
    /// mismatched tokens are ignored (return `None`), matching C.
    pub fn unregister(&mut self, token: u64, expected: ObjectKind) -> Option<T> {
        let index = self.validate(token, expected).ok()?;
        let slot = &mut self.slots[index];
        slot.live = false;
        slot.value.take()
    }

    /// Shared validation for `resolve`/`unregister`: truncate the token, then
    /// check kind, epoch, liveness, slot kind, and generation in C's order.
    fn validate(&self, token: u64, expected: ObjectKind) -> Result<usize, ObjectError> {
        let t = token as u32;
        let kind = t & VD_TOK_KIND_MASK;
        let index = (t >> VD_TOK_INDEX_SHIFT) & VD_TOK_INDEX_MASK;
        let token_gen = (t >> VD_TOK_GEN_SHIFT) & VD_TOK_GEN_MASK;
        let epoch = (t >> VD_TOK_EPOCH_SHIFT) & VD_TOK_EPOCH_MASK;
        if kind != expected as u32 {
            return Err(ObjectError::KindMismatch);
        }
        if epoch != self.epoch16 as u32 {
            return Err(ObjectError::StaleEpoch);
        }
        if index as usize >= VD_OBJ_SLOTS {
            return Err(ObjectError::InvalidSlot);
        }
        let slot = &self.slots[index as usize];
        if !slot.live {
            return Err(ObjectError::SlotFree);
        }
        if slot.kind != expected {
            return Err(ObjectError::KindMismatch);
        }
        if (slot.slot_gen as u32 & VD_TOK_GEN_MASK) != token_gen {
            return Err(ObjectError::StaleGeneration);
        }
        Ok(index as usize)
    }
}
