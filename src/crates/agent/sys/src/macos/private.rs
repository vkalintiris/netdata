// SPDX-License-Identifier: GPL-3.0-or-later
//! Functions of Apple without documentation. They are looked up when they are used first and not linked: dyld would not start
//! a program that is linked to one that is gone.

use std::ffi::{CStr, c_void};
use std::io;
use std::ptr::NonNull;

use objc2_core_foundation::{CFRetained, CFType, ConcreteType};

/// A library that is never closed.
pub(super) struct Library {
    handle: NonNull<c_void>,
    path: &'static CStr,
}

impl Library {
    /// Do not look for the file before: most libraries of Apple are only in the cache that all programs share.
    pub fn open(path: &'static CStr) -> io::Result<Self> {
        // SAFETY: the path ends in zero. Libraries of the system run nothing here that depends on us
        let handle = unsafe { libc::dlopen(path.as_ptr(), libc::RTLD_LAZY | libc::RTLD_LOCAL) };
        let missing = || io::Error::other(format!("macOS has no {}", path.to_string_lossy()));
        let handle = NonNull::new(handle).ok_or_else(missing)?;
        Ok(Self { handle, path })
    }

    /// One of its functions.
    ///
    /// # Safety
    ///
    /// `F` is the type of a pointer to a function of C with the arguments and the result that this one has.
    pub unsafe fn function<F: Copy>(&self, name: &CStr) -> io::Result<F> {
        const { assert!(size_of::<F>() == size_of::<*mut c_void>()) };
        // SAFETY: the library is open, and the name ends in zero
        let address = unsafe { libc::dlsym(self.handle.as_ptr(), name.as_ptr()) };
        if address.is_null() {
            return Err(io::Error::other(format!(
                "{} has no {}() any more",
                self.path.to_string_lossy(),
                name.to_string_lossy()
            )));
        }
        // SAFETY: the sizes are equal, and the caller knows the type
        Ok(unsafe { std::mem::transmute_copy(&address) })
    }
}

/// What a function gives whose name has `Copy` or `Create`: an object that we release, or nothing.
pub(super) type Given = Option<NonNull<CFType>>;
/// What one with `Get` in its name gives: an object that belongs to another one.
pub(super) type Lent = *const CFType;

/// Takes over an object.
///
/// # Safety
///
/// It was just given to us and nobody else releases it.
pub(super) unsafe fn owned(object: Given) -> Option<CFRetained<CFType>> {
    // SAFETY: the caller says so
    object.map(|object| unsafe { CFRetained::from_raw(object) })
}

/// The same, when it has the expected type.
///
/// # Safety
///
/// As for [`owned`].
pub(super) unsafe fn owned_as<T: ConcreteType>(object: Given) -> Option<CFRetained<T>> {
    // SAFETY: the caller says so
    unsafe { owned(object) }?.downcast().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_is_gone_is_an_error_with_its_name() {
        let error = Library::open(c"/usr/lib/libNoSuch.dylib").err().unwrap();
        assert!(error.to_string().contains("libNoSuch"));
        let library = Library::open(c"/usr/lib/libSystem.B.dylib").unwrap();
        type Function = unsafe extern "C" fn() -> libc::pid_t;
        // SAFETY: that is its type
        let pid = unsafe { library.function::<Function>(c"getpid") }.unwrap();
        // SAFETY: as above
        assert_eq!(unsafe { pid() }.cast_unsigned(), std::process::id());
        // SAFETY: it is not called
        let error = unsafe { library.function::<Function>(c"NoSuchFunction") };
        assert!(error.err().unwrap().to_string().contains("NoSuchFunction"));
    }
}
