use super::*;

#[test]
fn test_ion_free_list_first_fit_and_split() {
    let mut list = FreeList::new(100);
    assert_eq!(list.free_bytes(), 100);
    assert_eq!(list.alloc(30), Some(0));
    assert_eq!(list.alloc(20), Some(30));
    assert_eq!(list.free_bytes(), 50);
    assert_eq!(list.alloc(25), Some(50));
    assert_eq!(list.alloc(25), Some(75));
    assert_eq!(list.alloc(25), None);
    assert_eq!(list.free_bytes(), 0);
}

#[test]
fn test_ion_free_list_coalesces_adjacent_ranges() {
    let mut list = FreeList::new(64);
    assert_eq!(list.alloc(16), Some(0));
    assert_eq!(list.alloc(16), Some(16));
    list.free(0, 16);
    assert_eq!(list.free_bytes(), 48);
    list.free(16, 16);
    assert_eq!(list.free_bytes(), 64);
    assert_eq!(list.alloc(64), Some(0));
}

#[test]
fn test_ion_free_list_reuses_lower_freed_range() {
    let mut list = FreeList::new(100);
    assert_eq!(list.alloc(60), Some(0));
    assert_eq!(list.alloc(20), Some(60));
    list.free(60, 20);
    assert_eq!(list.alloc(10), Some(60));
    assert_eq!(list.alloc(10), Some(70));
    assert_eq!(list.alloc(10), Some(80));
    assert_eq!(list.alloc(10), Some(90));
    assert_eq!(list.alloc(10), None);
}

#[test]
fn test_ion_reserved_size_parsing() {
    assert_eq!(parse_reserved("0x2000000\n"), Some(0x200_0000));
    assert_eq!(parse_reserved("2000000"), Some(0x200_0000));
    assert_eq!(parse_reserved("nope"), None);
}

#[test]
fn test_ion_initial_allocation_matches_vendor_policy() {
    let thirty_two_mb = 32 * 1024 * 1024;
    assert_eq!(choose_initial_len(thirty_two_mb, None), thirty_two_mb);
    assert_eq!(
        choose_initial_len(thirty_two_mb, Some(8 * 1024 * 1024)),
        8 * 1024 * 1024
    );
    assert_eq!(choose_initial_len(2 * 1024 * 1024, None), 2 * 1024 * 1024);
    assert_eq!(
        choose_initial_len(thirty_two_mb, Some(256)),
        4 * 1024 * 1024
    );
    assert_eq!(choose_initial_len(1024 * 1024 + 123, None), 1024 * 1024);
}

#[test]
fn test_ion_alignment_and_ioctl_encoding() {
    assert_eq!(align_up(1, 32), Some(32));
    assert_eq!(align_up(32, 32), Some(32));
    assert_eq!(align_up(usize::MAX, 32), None);
    assert_eq!(ioc(IOC_READ | IOC_WRITE, b'I', 0, 20), 0xc014_4900);
    assert_eq!(
        ION_IOC_ALLOC,
        ioc(
            IOC_READ | IOC_WRITE,
            b'I',
            0,
            std::mem::size_of::<IonAllocationData>(),
        )
    );
}

fn assert_send_sync<T: Send + Sync>() {}

#[test]
fn test_ion_buffer_is_send_and_sync() {
    assert_send_sync::<IonBuffer>();
}

#[test]
fn test_ion_pool_claim_is_exclusive_and_released() {
    let claim = claim_pool().expect("first claim");
    assert!(matches!(claim_pool(), Err(IonError::PoolAlreadyClaimed)));
    assert!(matches!(IonPool::new(), Err(IonError::PoolAlreadyClaimed)));
    drop(claim);
    let claim = claim_pool().expect("claim released after drop");
    drop(claim);
}
