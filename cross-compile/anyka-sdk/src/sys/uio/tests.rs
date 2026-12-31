use super::*;

#[test]
fn test_uio_sysreg_ioctl_number_matches_arm_abi() {
    assert_eq!(AKUIO_SYSREG_WRITE, 0x400c_5564);
}

#[test]
fn test_uio_ioctl_encoding_matches_generic_linux() {
    assert_eq!(ioc(IOC_WRITE, b'U', 101, 4), 0x4004_5565);
    assert_eq!(ioc(2, b'U', 101, 4), 0x8004_5565);
    assert_eq!(ioc(3, b'I', 0, 20), 0xc014_4900);
}

#[test]
fn test_uio_parse_hex_accepts_sysfs_values() {
    assert_eq!(parse_hex("0x20020000\n"), Some(0x2002_0000));
    assert_eq!(parse_hex("20020000"), Some(0x2002_0000));
    assert_eq!(parse_hex("0x430"), Some(0x430));
    assert_eq!(parse_hex("not-hex"), None);
}

#[test]
fn test_uio_align_up() {
    assert_eq!(align_up(0x430, 0x1000), Some(0x1000));
    assert_eq!(align_up(0x1000, 0x1000), Some(0x1000));
    assert_eq!(align_up(usize::MAX, 0x1000), None);
}
