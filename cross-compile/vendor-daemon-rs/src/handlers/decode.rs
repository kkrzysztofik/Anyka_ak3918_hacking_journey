//! Pure little-endian payload decoding shared by the command handlers.
//!
//! Every read validates its length and returns `None` for a short payload,
//! which the handlers map to `STATUS_ERROR` exactly as the C daemon does
//! (`req too short` checks before any other validation). Response encoders
//! live here too so every handler produces the same wire bytes.

#[cfg(test)]
mod tests;

/// Read a little-endian `u16` at `offset`.
pub fn u16_at(payload: &[u8], offset: usize) -> Option<u16> {
    let bytes = payload.get(offset..offset + 2)?;
    Some(u16::from_le_bytes([bytes[0], bytes[1]]))
}

/// Read a little-endian `u32` at `offset`.
pub fn u32_at(payload: &[u8], offset: usize) -> Option<u32> {
    let bytes = payload.get(offset..offset + 4)?;
    Some(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
}

/// Read a little-endian `i32` at `offset`.
pub fn i32_at(payload: &[u8], offset: usize) -> Option<i32> {
    let bytes = payload.get(offset..offset + 4)?;
    Some(i32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
}

/// Read a little-endian `u64` at `offset`.
pub fn u64_at(payload: &[u8], offset: usize) -> Option<u64> {
    let bytes = payload.get(offset..offset + 8)?;
    let mut array = [0u8; 8];
    array.copy_from_slice(bytes);
    Some(u64::from_le_bytes(array))
}

/// Copy the sensor-config path from a `CMD_VI_MATCH_SENSOR` payload.
///
/// C copies at most 511 bytes and NUL-terminates (`char path[512]`); the
/// copy stops at the first NUL so embedded terminators cannot smuggle a
/// second path. The returned vector never contains a NUL.
pub fn sensor_path(payload: &[u8]) -> Vec<u8> {
    let end = payload.len().min(511);
    let mut path = Vec::with_capacity(end);
    for &byte in &payload[..end] {
        if byte == 0 {
            break;
        }
        path.push(byte);
    }
    path
}

/// Read the 12 `i32` channel-attr values of `CMD_VI_SET_CHANNEL_ATTR`
/// starting at `offset`: crop left/top/width/height, then main width/height/
/// max width/max height, then the same six for sub. The max fields are read
/// but ignored by the handler (the SDK has no channel max).
pub fn channel_values(payload: &[u8], offset: usize) -> Option<[i32; 12]> {
    let mut values = [0i32; 12];
    for (i, value) in values.iter_mut().enumerate() {
        *value = i32_at(payload, offset + i * 4)?;
    }
    Some(values)
}

/// Read the flip/mirror flags of `CMD_VI_SET_FLIP_MIRROR`: bytes 8 and 9
/// of the 10-byte payload; any nonzero byte means true, like C's truthiness.
pub fn flip_mirror(payload: &[u8]) -> Option<(bool, bool)> {
    if payload.len() < 10 {
        return None;
    }
    Some((payload[8] != 0, payload[9] != 0))
}

/// Encode an object token as 8 little-endian bytes.
pub fn token_payload(token: u64) -> Vec<u8> {
    token.to_le_bytes().to_vec()
}

/// Encode a sensor resolution as four little-endian `i32`s: width, height,
/// and the two max fields (zero — the SDK reports no channel maximums).
pub fn resolution_payload(width: u32, height: u32) -> Vec<u8> {
    let mut payload = Vec::with_capacity(16);
    for value in [width as i32, height as i32, 0, 0] {
        payload.extend_from_slice(&value.to_le_bytes());
    }
    payload
}

/// Encode little-endian `i32`s as a response payload.
pub fn i32_payload(values: &[i32]) -> Vec<u8> {
    let mut payload = Vec::with_capacity(values.len() * 4);
    for value in values {
        payload.extend_from_slice(&value.to_le_bytes());
    }
    payload
}

/// Encode a last-error number as 4 little-endian bytes.
pub fn error_no_payload(number: i32) -> Vec<u8> {
    number.to_le_bytes().to_vec()
}

/// Encode a last-error message NUL-terminated, terminator included. An
/// empty message encodes as just the terminator (the C daemon answers the
/// no-error case with the literal `"(null)"`; see the module docs).
pub fn error_str_payload(message: &str) -> Vec<u8> {
    let mut payload = message.as_bytes().to_vec();
    payload.push(0);
    payload
}
