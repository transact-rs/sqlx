use crate::{SqliteOwnedBuf};
use libsqlite3_sys::{sqlite3_compileoption_used, sqlite3_free, sqlite3_malloc64};
use sqlx_core::Error;
use std::alloc::{AllocError, Allocator, Layout};
use std::ffi::{c_void, CString};
use std::mem::ManuallyDrop;
use std::ptr::NonNull;
use std::str::FromStr;
use std::sync::LazyLock;

//We need to know SQLITE_4_BYTE_ALIGNED_MALLOC
//SAFETY: This usize must be accurate
static SQLITE_ALIGN: LazyLock<usize> = LazyLock::new(|| {
    let align_4 = unsafe {
        //SAFETY: CString will give us a valid string, and no other invariants are specified: https://www.sqlite.org/c3ref/compileoption_get.html
        sqlite3_compileoption_used(
            CString::from_str("SQLITE_4_BYTE_ALIGNED_MALLOC")
                .unwrap()
                .as_ptr(),
        ) != 0
    };
    if align_4 {
        4usize
    } else {
        8usize
    } //8 guaranteed by https://www.sqlite.org/c3ref/free.html
});

//SAFETY: Sqlite must be thread safe
///# SqliteAlloc
/// Implementation of [`Allocator`] on top of Sqlite. Notably, `From<Vec<u8,SqliteAlloc>>` is
/// implemented for [`SqliteOwnedBuf`], as is `From<SqliteOwnedBuf` for `Vec<u8,SqliteAlloc>>`,
/// providing a nice API to work with Sqlite owned data around [`SqliteConnection::serialize`]
/// and [`SqliteConnection::deserialize`]
#[derive(Clone, Copy, Default)]
pub struct SqliteAlloc;

unsafe impl Allocator for SqliteAlloc {
    fn allocate(&self, layout: Layout) -> Result<NonNull<[u8]>, AllocError> {
        if layout.align() > *SQLITE_ALIGN {
            return Err(AllocError {});
        } else if layout.size() == 0 {
            return Ok(layout
                .dangling_ptr()
                .cast_slice(layout.size() * size_of::<u8>()));
        }

        //SAFETY: layout is not zero and didn't ask for higher alignment than sqlite is guaranteed to provide.
        //SAFETY:  All other input are valid as per https://www.sqlite.org/c3ref/free.html
        let alloc_ptr =
            unsafe { sqlite3_malloc64(layout.size().try_into().map_err(|_| AllocError)?) }
                as *mut u8;
        //Use of checked NonNull handles if sqlite3_malloc64 returned NULL, which it will in an OOM situation
        NonNull::new(alloc_ptr.cast_slice(layout.size() * size_of::<u8>())).ok_or(AllocError {})
    }

    unsafe fn deallocate(&self, ptr: NonNull<u8>, layout: Layout) {
        if layout.align() > *SQLITE_ALIGN {
            unreachable!("This allocator cannot allocate pointers with this layout! You have invoked Undefined Behavior!")
        }
        if layout.size() == 0 {
            return; //Zero-sized layouts need not be deallocated
        }
        let c_ptr = ptr.as_ptr() as *mut c_void;

        //SAFETY: the contract of this unsafe function guarantees that
        //SAFETY: pointer the was allocated with this allocator, and the
        //SAFETY: allocate function will always return values allocated from sqlite3_malloc64,
        //SAFETY: except for ZSTs, which were excluded above.
        //SAFETY: Therefore, this call is valid as per https://www.sqlite.org/c3ref/free.html
        unsafe { sqlite3_free(c_ptr) }
    }
}

impl TryFrom<Vec<u8, SqliteAlloc>> for SqliteOwnedBuf {
    type Error = Error;

    fn try_from(vec: Vec<u8, SqliteAlloc>) -> Result<Self, Self::Error> {
        if vec.len() == 0 || vec.capacity() == 0 {
            return Err(Error::InvalidArgument(String::from(
                "Can only create a SqliteOwnedBuf from a non-empty vec that has allocated",
            )));
        }

        //SAFETY: this guarantees that Vec doesn't free the memory for us
        let mut value = ManuallyDrop::new(vec);

        let size = value.len();
        let ptr = value.as_mut_ptr();

        //SAFETY: The above requirement of SqliteAlloc as the allocator for the Vec guarantees the pointer came from the specified allocator
        Ok(unsafe { SqliteOwnedBuf::from_raw(ptr, size).expect("Always returns some") })
    }
}

impl Into<Vec<u8, SqliteAlloc>> for SqliteOwnedBuf {
    fn into(self) -> Vec<u8, SqliteAlloc> {
        let (ptr, len) = self.into_raw();
        //SAFETY: ptr is guaranteed to point to a valid array of len u8s backed by len storage.
        //SAFETY: SqliteAlloc guarantees it is safe to use it to dealloc any memory allocated by Sqlite, like SqliteOwnedBuf
        unsafe {
            Vec::<u8, SqliteAlloc>::from_raw_parts_in(ptr, len, len, SqliteAlloc)
        }
    }
}