#![cfg(feature = "sqlite-allocator-api")]

use std::alloc::{Allocator, Layout, handle_alloc_error};

#[test]
fn basic_alloc() {
    let alloc = SqliteAlloc;
    let layout = Layout::new::<[u8; 16]>();
    let ptr = alloc.allocate(layout).unwrap();
    unsafe { alloc.deallocate(ptr.cast(),layout) }
}

#[test]
fn allocate_zeroed() {
    unsafe {
        let layout = Layout::from_size_align(1024, 1).unwrap();
        let ptr =
            SqliteAlloc.allocate_zeroed(layout.clone()).unwrap_or_else(|_| handle_alloc_error(layout));

        let mut i = ptr.as_ptr() as *mut u8;
        let end = i.add(layout.size());
        while i < end {
            assert_eq!(*i, 0);
            i = i.add(1);
        }
        SqliteAlloc.deallocate(ptr.cast(), layout);
    }
}

#[test]
fn create_owned_buf() {
    let mut vec: Vec<u8, _> = Vec::with_capacity_in(5, SqliteAlloc);
    let vec_ptr = vec.as_ptr();
    vec.extend_from_slice(&[0,1,2,3,4]);
    let mut buf = SqliteOwnedBuf::try_from(vec).unwrap();
    buf[0] = 1;
    assert_eq!(buf[0], 1);
    assert_eq!(buf[4], 4);
}
