// SPDX-License-Identifier: GPL-3.0-or-later
//! The processes of this host, from `kern.proc`. For those of other users it takes root, or `security.bsd.see_other_uids`.

use std::ffi::{c_char, c_int};
use std::io;

use super::sysctl;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Process {
    pub pid: i32,
    pub parent: i32,
    /// The effective one.
    pub uid: u32,
    /// At most 19 bytes.
    pub name: String,
    /// Microseconds since the epoch.
    pub started: u64,
}

/// All that this process may see, in no particular order.
pub fn all() -> io::Result<Vec<Process>> {
    let process = |record: &libc::kinfo_proc| Process {
        pid: record.ki_pid,
        parent: record.ki_ppid,
        uid: record.ki_uid,
        name: text(&record.ki_comm),
        started: microseconds(record.ki_start),
    };
    Ok(records()?.iter().map(process).collect())
}

/// The same with all that the kernel tells of each.
pub fn records() -> io::Result<Vec<libc::kinfo_proc>> {
    // not KERN_PROC_ALL, which has a record for each thread
    let value = sysctl::bytes_of(&[libc::CTL_KERN, libc::KERN_PROC, libc::KERN_PROC_PROC])?;
    let size = c_int::try_from(size_of::<libc::kinfo_proc>()).map_err(io::Error::other)?;
    let records: Vec<libc::kinfo_proc> = sysctl::structures_in(&value).collect();
    if records.iter().any(|record| record.ki_structsize != size) {
        return Err(io::Error::other("this kernel has another kinfo_proc"));
    }
    Ok(records)
}

/// The arguments, each with a zero at its end. Empty for a process of the kernel.
pub fn arguments(pid: i32) -> io::Result<Vec<u8>> {
    sysctl::bytes_of(&[libc::CTL_KERN, libc::KERN_PROC, libc::KERN_PROC_ARGS, pid])
}

fn text(name: &[c_char]) -> String {
    let bytes = name.iter().map(|c| c.cast_unsigned());
    let bytes: Vec<u8> = bytes.take_while(|c| *c != 0).collect();
    String::from_utf8_lossy(&bytes).into_owned()
}

fn microseconds(time: libc::timeval) -> u64 {
    let seconds = u64::try_from(time.tv_sec).unwrap_or(0);
    seconds.saturating_mul(1_000_000) + u64::try_from(time.tv_usec).unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn this_process_is_among_them() {
        let own = nix::unistd::getpid().as_raw();
        let all = all().unwrap();
        let found: Vec<_> = all.iter().filter(|process| process.pid == own).collect();
        assert_eq!(found.len(), 1, "one record, however many threads");
        assert_eq!(found[0].parent, nix::unistd::getppid().as_raw());
        assert_eq!(found[0].uid, nix::unistd::geteuid().as_raw());
        assert!(!found[0].name.is_empty() && found[0].started > 0);
        let program = std::env::args().next().unwrap();
        assert!(arguments(own).unwrap().starts_with(program.as_bytes()));
        assert!(arguments(i32::MAX).is_err());
    }
}
