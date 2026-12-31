// SPDX-License-Identifier: GPL-3.0-or-later
//! System calls that only FreeBSD has.

use std::ffi::{CString, c_int, c_void};
use std::io;
use std::os::fd::RawFd;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;

use nix::errno::Errno;

/// Closes `first` and all descriptors above it. Only right before the command is executed, or when all of them came from
/// the caller: what this program still uses must not be among them.
pub fn close_from(first: RawFd) -> io::Result<()> {
    // SAFETY: the call takes an integer and cannot fail. What it closes nobody owns, by the rule above.
    unsafe { libc::closefrom(first) };
    Ok(())
}

/// Gives all signals their usual effect.
pub fn reset_dispositions() {
    /// `_SIG_MAXSIG`: the real time signals are the upper half.
    const LAST: c_int = 128;
    // SAFETY: all zero is a valid value of this structure: SIG_DFL, no flags, an empty mask.
    let usual: libc::sigaction = unsafe { std::mem::zeroed() };
    for signal in 1..=LAST {
        // Refused for SIGKILL and SIGSTOP, which always have their usual effect, and for numbers without a signal.
        // SAFETY: `usual` lives through the call and names no handler.
        unsafe { libc::sigaction(signal, &usual, std::ptr::null_mut()) };
    }
}

// From unistd.h and sys/acl.h; the libc crate does not have them.
const ACL_TYPE_NFS4: c_int = 4;
unsafe extern "C" {
    fn lpathconf(path: *const libc::c_char, name: c_int) -> libc::c_long;
    fn acl_get_link_np(path: *const libc::c_char, kind: c_int) -> *mut c_void;
    fn acl_is_trivial_np(acl: *mut c_void, trivial: *mut c_int) -> c_int;
    fn acl_free(object: *mut c_void) -> c_int;
}

/// Whether `path` itself, not what a link points to, has an NFSv4 access control list that says more than its mode.
pub fn has_nfs4_acl(path: &Path) -> io::Result<bool> {
    let path = CString::new(path.as_os_str().as_bytes())?;

    Errno::clear();
    // SAFETY: `path` is a C string that lives through the call.
    let supported = unsafe { lpathconf(path.as_ptr(), libc::_PC_ACL_NFS4) };
    if supported < 0 && !matches!(Errno::last_raw(), 0 | libc::EINVAL) {
        return Err(io::Error::last_os_error());
    }
    if supported <= 0 {
        return Ok(false);
    }

    // SAFETY: as above. The result is null or a list that acl_free() must release.
    let acl = unsafe { acl_get_link_np(path.as_ptr(), ACL_TYPE_NFS4) };
    if acl.is_null() {
        return Err(io::Error::last_os_error());
    }
    let mut trivial = 0;
    // SAFETY: `acl` is a list that was not released yet, and `trivial` a valid place for an integer.
    let result = unsafe { acl_is_trivial_np(acl, &mut trivial) };
    let error = io::Error::last_os_error();
    // SAFETY: `acl` came from acl_get_link_np() and is not used after this.
    unsafe { acl_free(acl) };
    if result != 0 {
        return Err(error);
    }
    Ok(trivial == 0)
}
