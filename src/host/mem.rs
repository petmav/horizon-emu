//! Memory for the guest's RAM: zeroed, page aligned, and costing physical
//! memory only where it is touched.
//!
//! Windows does charge the whole length against the commit limit (physical
//! memory and page file together) when it is made, where Unix does not.

use std::{io, ptr::NonNull};

/// `len` zeroed, readable and writable bytes, at least page aligned, until
/// [`free`]. Fails for a `len` of 0.
#[cfg(unix)]
pub fn alloc(len: usize) -> io::Result<NonNull<u8>> {
    // SAFETY: anonymous private mapping; no existing memory is affected.
    let host = unsafe {
        libc::mmap(
            std::ptr::null_mut(),
            len,
            libc::PROT_READ | libc::PROT_WRITE,
            libc::MAP_PRIVATE | libc::MAP_ANON,
            -1,
            0,
        )
    };
    if host == libc::MAP_FAILED {
        return Err(io::Error::last_os_error());
    }
    NonNull::new(host.cast()).ok_or_else(|| io::Error::other("mapped at address 0"))
}

/// Gives back what [`alloc`] made.
///
/// # Safety
///
/// `host` and `len` are those of one `alloc`, not freed before, and nothing
/// uses the memory afterwards.
#[cfg(unix)]
pub unsafe fn free(host: *mut u8, len: usize) {
    // SAFETY: `host`/`len` are exactly what mmap returned (the caller's
    // contract).
    unsafe { libc::munmap(host.cast(), len) };
}

/// `len` zeroed, readable and writable bytes, at least page aligned, until
/// [`free`]. Fails for a `len` of 0.
#[cfg(windows)]
pub fn alloc(len: usize) -> io::Result<NonNull<u8>> {
    use windows_sys::Win32::System::Memory::{
        MEM_COMMIT, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc,
    };
    // SAFETY: a new region at an address of the system's choosing; no
    // existing memory is affected.
    let host = unsafe {
        VirtualAlloc(
            std::ptr::null(),
            len,
            MEM_RESERVE | MEM_COMMIT,
            PAGE_READWRITE,
        )
    };
    NonNull::new(host.cast()).ok_or_else(io::Error::last_os_error)
}

/// Gives back what [`alloc`] made.
///
/// # Safety
///
/// `host` and `len` are those of one `alloc`, not freed before, and nothing
/// uses the memory afterwards.
#[cfg(windows)]
pub unsafe fn free(host: *mut u8, _len: usize) {
    use windows_sys::Win32::System::Memory::{MEM_RELEASE, VirtualFree};
    // SAFETY: `host` is the base of a region VirtualAlloc reserved (the
    // caller's contract); MEM_RELEASE takes a length of 0.
    unsafe { VirtualFree(host.cast(), 0, MEM_RELEASE) };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn memory_is_zeroed_page_aligned_and_writable_to_its_end() {
        let len = 256 << 20;
        let host = alloc(len).unwrap();
        assert_eq!(host.as_ptr() as usize % 4096, 0);
        // SAFETY: `len` bytes just allocated, used by nobody else.
        unsafe {
            let bytes = std::slice::from_raw_parts_mut(host.as_ptr(), len);
            for offset in [0, len / 2, len - 1] {
                assert_eq!(bytes[offset], 0);
                bytes[offset] = 0xA5;
                assert_eq!(bytes[offset], 0xA5);
            }
            free(host.as_ptr(), len);
        }
    }

    #[test]
    fn no_bytes_is_an_error() {
        assert!(alloc(0).is_err());
    }
}
