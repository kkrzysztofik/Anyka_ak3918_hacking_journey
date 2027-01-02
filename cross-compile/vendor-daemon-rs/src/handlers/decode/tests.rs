//! Pure decode-helper tests: little-endian reads, the C path copy, the
//! channel-attr/flip-mirror layouts, and response encoding.

use super::*;

#[test]
fn test_le_reads_at_offsets_and_reject_short_payloads() {
    let payload = [0x01u8, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08];
    assert_eq!(u16_at(&payload, 0), Some(0x0201));
    assert_eq!(u32_at(&payload, 0), Some(0x0403_0201));
    assert_eq!(i32_at(&payload, 4), Some(0x0807_0605));
    assert_eq!(u64_at(&payload, 0), Some(0x0807_0605_0403_0201));
    // Reads that run past the end are `None` (the handlers map that to
    // STATUS_ERROR).
    assert_eq!(u16_at(&payload, 7), None);
    assert_eq!(u32_at(&payload, 5), None);
    assert_eq!(u64_at(&payload, 1), None);
    // Negative i32 round-trips through two's complement.
    let payload = (-1_i32).to_le_bytes().to_vec();
    assert_eq!(i32_at(&payload, 0), Some(-1));
}

#[test]
fn test_sensor_path_copies_at_most_511_and_stops_at_nul() {
    // Full copy under the limit; empty payload is an empty path.
    assert_eq!(sensor_path(b"abc"), b"abc".to_vec());
    assert_eq!(sensor_path(&[]), Vec::<u8>::new());
    // Stop at the first NUL like C's `char *` usage.
    assert_eq!(sensor_path(b"ab\0cd"), b"ab".to_vec());
    // Copy at most 511 bytes.
    let long = vec![b'x'; 600];
    let path = sensor_path(&long);
    assert_eq!(path.len(), 511);
    assert!(path.iter().all(|b| *b == b'x'));
}

#[test]
fn test_channel_values_requires_56_bytes_from_offset() {
    let mut payload = vec![0u8; 56];
    // 12 i32s: crop l/t/w/h, main w/h/max, sub w/h/max.
    for (i, value) in [1i32, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12]
        .into_iter()
        .enumerate()
    {
        payload[8 + i * 4..][..4].copy_from_slice(&value.to_le_bytes());
    }
    assert_eq!(
        channel_values(&payload, 8),
        Some([1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12])
    );
    // Short payload or not enough room from the offset: `None`. Twelve
    // `i32`s need 48 bytes, so offset 0 of a 47-byte payload fails while
    // offset 8 of the same payload succeeds.
    assert_eq!(channel_values(&payload[..55], 8), None);
    assert_eq!(channel_values(&payload[..47], 0), None);
    assert!(channel_values(&payload[..56], 8).is_some());
}

#[test]
fn test_flip_mirror_maps_nonzero_bytes_to_true() {
    let mut payload = vec![0u8; 10];
    payload[8] = 1;
    payload[9] = 2;
    assert_eq!(flip_mirror(&payload), Some((true, true)));
    payload[8] = 0;
    assert_eq!(flip_mirror(&payload), Some((false, true)));
    assert_eq!(flip_mirror(&payload[..9]), None);
}

#[test]
fn test_response_payloads_exact_bytes() {
    assert_eq!(
        token_payload(0x0102_0304_0506_0708),
        vec![0x08, 0x07, 0x06, 0x05, 0x04, 0x03, 0x02, 0x01]
    );
    // [width, height, 0, 0] as four little-endian i32s.
    let mut expected = Vec::new();
    for value in [1280i32, 720, 0, 0] {
        expected.extend_from_slice(&value.to_le_bytes());
    }
    assert_eq!(resolution_payload(1280, 720), expected);
    // Arbitrary i32 lists encode little-endian, one after another.
    assert_eq!(
        i32_payload(&[1, -2]),
        [1, 0, 0, 0, 0xFE, 0xFF, 0xFF, 0xFF].to_vec()
    );
    assert_eq!(i32_payload(&[]), Vec::<u8>::new());
    assert_eq!(error_no_payload(-1), (-1i32).to_le_bytes().to_vec());
    assert_eq!(error_no_payload(0), 0i32.to_le_bytes().to_vec());
    // NUL-terminated, terminator included.
    assert_eq!(error_str_payload("boom"), b"boom\0".to_vec());
    // No message -> just the terminator.
    assert_eq!(error_str_payload(""), vec![0]);
}
