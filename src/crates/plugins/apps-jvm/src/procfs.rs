// SPDX-License-Identifier: GPL-3.0-or-later
//! Bounded reads of the kernel's records of one process.

use std::fs::File;
use std::io::{self, Read};
use std::os::fd::BorrowedFd;
use std::path::Path;

use rustix::fs::{Mode, OFlags};

/// Larger records are of no use to us.
const RECORD_LIMIT: u64 = 64 * 1024;

fn bounded(file: File, limit: u64) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    file.take(limit + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > limit {
        return Err(io::ErrorKind::FileTooLarge.into());
    }
    Ok(bytes)
}

/// A record below an open process directory.
pub fn record_at(task: BorrowedFd<'_>, name: &str, limit: u64) -> io::Result<Vec<u8>> {
    let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let file = rustix::fs::openat(task, name, flags, Mode::empty())?;
    bounded(File::from(file), limit)
}

pub fn record(path: &Path) -> Option<Vec<u8>> {
    bounded(File::open(path).ok()?, RECORD_LIMIT).ok()
}

/// The PIDs of a process in its nested PID namespaces, the host's first.
pub fn namespace_pids(status: &[u8]) -> Option<Vec<u32>> {
    let line = status
        .split(|&b| b == b'\n')
        .find_map(|line| line.strip_prefix(b"NSpid:"))?;
    let pids = std::str::from_utf8(line)
        .ok()?
        .split_ascii_whitespace()
        .map(|word| word.parse().ok().filter(|&pid| pid != 0))
        .collect::<Option<Vec<u32>>>()?;
    (!pids.is_empty()).then_some(pids)
}

/// Name and start time of the process of a `stat` record.
pub fn stat_identity(stat: &[u8]) -> Option<(u32, &[u8], u64)> {
    let open = stat.iter().position(|&b| b == b'(')?;
    let close = stat.iter().rposition(|&b| b == b')')?;
    let pid = std::str::from_utf8(stat.get(..open)?)
        .ok()?
        .trim()
        .parse()
        .ok()?;
    let name = stat.get(open + 1..close)?;
    // the state is the first field after the name; the start time the twentieth
    let start = std::str::from_utf8(stat.get(close + 1..)?)
        .ok()?
        .split_ascii_whitespace()
        .nth(19)?
        .parse()
        .ok()?;
    Some((pid, name, start))
}
