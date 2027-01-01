// SPDX-License-Identifier: GPL-3.0-or-later
//! The list of the mounted file systems, from `getfsstat()`.

use std::ffi::OsStr;
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::path::PathBuf;
use std::ptr;

use super::sysctl;

/// A mounted file system.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Mount {
    pub point: PathBuf,
    pub filesystem: String,
    pub read_only: bool,
    /// The file system of `/`.
    pub root: bool,
}

/// The flags are numbers of another width on each system.
fn has(flags: impl Into<u64>, flag: u64) -> bool {
    flags.into() & flag != 0
}

/// The mounted file systems, in the order in which they were mounted.
///
/// No file system is asked for anything, so a server that is gone does not delay it. The numbers about sizes that the
/// kernel has here are those of the last time somebody asked, so they are not given.
pub fn mounts() -> io::Result<Vec<Mount>> {
    const ONE: usize = size_of::<libc::statfs>();
    // SAFETY: with a null buffer it only counts
    let count = unsafe { libc::getfsstat(ptr::null_mut(), 0, libc::MNT_NOWAIT) };
    let mut places = usize::try_from(count).map_err(|_| io::Error::last_os_error())? + 8;
    loop {
        // SAFETY: a structure of numbers and arrays of them, so zeros are a value of it
        let mut all = vec![unsafe { std::mem::zeroed::<libc::statfs>() }; places];
        let size = (places * ONE).try_into().map_err(io::Error::other)?;
        // SAFETY: there is room for `size` bytes
        let filled = unsafe { libc::getfsstat(all.as_mut_ptr(), size, libc::MNT_NOWAIT) };
        let filled = usize::try_from(filled).map_err(|_| io::Error::last_os_error())?;
        // a full buffer may have left some out
        if filled < places {
            all.truncate(filled);
            return Ok(all
                .iter()
                .map(|one| Mount {
                    point: OsStr::from_bytes(&sysctl::text_in(&one.f_mntonname)).into(),
                    filesystem: String::from_utf8_lossy(&sysctl::text_in(&one.f_fstypename))
                        .into_owned(),
                    read_only: has(one.f_flags, libc::MNT_RDONLY as _),
                    root: has(one.f_flags, libc::MNT_ROOTFS as _),
                })
                .collect());
        }
        places *= 2;
    }
}
