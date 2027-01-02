use super::*;

fn assert_send<T: Send>() {}

#[test]
fn test_pcm_ioctl_constants_match_arm_abi() {
    assert_eq!(IOC_PREPARE, 0x0000_50E0);
    assert_eq!(IOC_RESUME, 0x0000_50E1);
    assert_eq!(IOC_PAUSE, 0x0000_50E2);
    assert_eq!(IOC_RSTBUF, 0x0000_50E3);
    assert_eq!(IOC_NOTICE_END, 0x0000_50E9);
    assert_eq!(IOC_GETTIMER, 0x8004_50E6);
    assert_eq!(IOC_GET_STATUS, 0x8004_50E7);
    assert_eq!(IOC_GET_DATA_LENGTH, 0x8004_50E8);
    assert_eq!(IOC_GET_FEATS, 0x8040_50F0);
    assert_eq!(IOC_SET_PARS, 0x401C_50F2);
    assert_eq!(IOC_SET_SOURCES, 0x4004_5010);
    assert_eq!(IOC_SET_GAIN, 0x4004_5030);
    assert_eq!(IOC_SET_DEV, 0x4004_5070);
    assert_eq!(IOC_SET_SPEAKER, 0x4004_5081);
    assert_eq!(AI_DEVICE, "/dev/akpcm_cdev1");
    assert_eq!(AO_DEVICE, "/dev/akpcm_cdev0");
}

#[test]
fn test_pcm_struct_sizes_match_arm_abi() {
    assert_eq!(size_of::<PcmParams>(), 28);
    assert_eq!(size_of::<PcmFeatures>(), 64);
}

#[test]
fn test_dev_pcm_open_missing_device_returns_error() {
    for access in [PcmAccess::Read, PcmAccess::Write] {
        let result = DevPcm::open("/nonexistent/akpcm_cdev_missing", access);
        assert!(result.is_err());
    }
}

#[test]
fn test_dev_pcm_is_send() {
    assert_send::<DevPcm>();
}
