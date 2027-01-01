// SPDX-License-Identifier: GPL-3.0-or-later
//! Keeps the descriptors of the caller from the programs this one runs.

use std::io;

/// Marks every descriptor above 2 to be closed by `exec`.
pub fn close_inherited_on_exec() -> io::Result<()> {
    nd_sys::unix::close_range_on_exec(3, u32::MAX).or_else(|_| one_by_one())
}

/// For kernels before 5.11.
fn one_by_one() -> io::Result<()> {
    for entry in std::fs::read_dir("/proc/self/fd")? {
        let name = entry?.file_name();
        if let Some(number) = name.to_str().and_then(|name| name.parse::<i32>().ok())
            && number > 2
        {
            // one that another thread has closed meanwhile is no concern
            let _ = nd_sys::unix::set_close_on_exec(number);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::{fs::File, os::fd::AsFd};

    use nix::fcntl::{FcntlArg, FdFlag, fcntl};

    use super::*;

    #[test]
    fn both_ways_mark_what_was_inherited() {
        let file = File::open("/dev/null").unwrap();
        for close in [close_inherited_on_exec, one_by_one] {
            // a copy without the mark, as a caller would leave one
            let copy = nix::unistd::dup(file.as_fd()).unwrap();
            let marked = || {
                let flags = fcntl(&copy, FcntlArg::F_GETFD).unwrap();
                FdFlag::from_bits_truncate(flags).contains(FdFlag::FD_CLOEXEC)
            };
            assert!(!marked());
            close().unwrap();
            assert!(marked());
        }
    }
}
