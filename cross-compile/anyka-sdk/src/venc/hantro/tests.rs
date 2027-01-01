use super::*;

#[test]
fn test_hantro_input_requires_address_and_length() {
    assert!(HantroInput::new(0, 128).is_none());
    assert!(HantroInput::new(0x8000_1000, 0).is_none());
    let input = HantroInput::new(0x8000_1000, 128).expect("valid input");
    assert_eq!(input.phys(), 0x8000_1000);
    assert_eq!(input.len(), 128);
}
