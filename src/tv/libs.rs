//! Loading the TV's own libraries while the program runs.
//!
//! They are opened by name instead of being linked in, because the copies in
//! the build toolchain are empty stand-ins and the real ones differ between
//! TV models and system versions.

use anyhow::{Result, bail};
use std::ffi::{CStr, c_void};

/// A library that stays loaded for as long as the program runs.
pub struct Library {
    handle: *mut c_void,
    name: &'static CStr,
}

impl Library {
    pub fn open(name: &'static CStr) -> Result<Self> {
        // SAFETY: `name` ends in a zero byte.
        let handle = unsafe { libc::dlopen(name.as_ptr(), libc::RTLD_LAZY | libc::RTLD_GLOBAL) };
        if handle.is_null() {
            bail!("this TV has no {}", name.to_string_lossy());
        }
        Ok(Self { handle, name })
    }

    /// Looks up one function. `T` has to be a function pointer type.
    pub fn function<T: Copy>(&self, name: &CStr) -> Result<T> {
        assert_eq!(size_of::<T>(), size_of::<*mut c_void>());
        // SAFETY: the handle is open and `name` ends in a zero byte.
        let address = unsafe { libc::dlsym(self.handle, name.as_ptr()) };
        if address.is_null() {
            bail!("{} has no {}", self.name.to_string_lossy(), name.to_string_lossy());
        }
        // SAFETY: a non-null address of a function, read as a function pointer of the same size.
        Ok(unsafe { std::mem::transmute_copy(&address) })
    }
}

// Rust's standard library expects two functions that the toolchain's old C
// library does not have. These stand in for them.

/// Reads one value the system passed to the program at start-up.
#[unsafe(no_mangle)]
pub extern "C" fn getauxval(kind: libc::c_ulong) -> libc::c_ulong {
    let Ok(table) = std::fs::read("/proc/self/auxv") else { return 0 };
    let word = size_of::<libc::c_ulong>();
    for entry in table.chunks_exact(word * 2) {
        let read = |bytes: &[u8]| libc::c_ulong::from_ne_bytes(bytes.try_into().unwrap_or_default());
        let (entry_kind, value) = (read(&entry[..word]), read(&entry[word..]));
        if entry_kind == 0 {
            break;
        }
        if entry_kind == kind {
            return value;
        }
    }
    0
}

/// The number of the calling thread.
#[unsafe(no_mangle)]
pub extern "C" fn gettid() -> libc::pid_t {
    // SAFETY: this system call takes no arguments.
    unsafe { libc::syscall(libc::SYS_gettid) as libc::pid_t }
}
