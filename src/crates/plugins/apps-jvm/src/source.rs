// SPDX-License-Identifier: GPL-3.0-or-later
//! Finds the PerfData file of one Java process and opens it, with the privileges of apps.plugin.
//!
//! No path from the caller or from the process is followed. The kernel's map of the process names
//! the device and inode of the file it writes; the file is then looked up one component at a
//! time below the process's own `/tmp`, without following links, and must be that very file, owned
//! by the user of the process and private to it. Only then is it opened for reading, so a device or
//! a pipe put in its place is never opened.

use std::os::fd::{AsFd, AsRawFd, BorrowedFd, OwnedFd};
use std::path::Path;

use rustix::fs::{FileType, Mode, OFlags, Stat, fstat, major, minor, openat};
use rustix::io::Errno;

use crate::perfdata::{HEADER_BYTES, MAX_BYTES};
use crate::procfs;

const MAPS_LIMIT: u64 = 2 * 1024 * 1024;
const DIRECTORY: OFlags = OFlags::PATH
    .union(OFlags::DIRECTORY)
    .union(OFlags::NOFOLLOW)
    .union(OFlags::CLOEXEC);

/// One process: a later process with the same PID differs in its start time.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Owner {
    pub pid: u32,
    /// In clock ticks since boot, as `/proc/PID/stat` says.
    pub start_ticks: u64,
    pub uid: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SourceError {
    NoFile,
    Denied,
    Limit,
    /// The process or the file is not what it should be, or changed under our hands.
    Ambiguous,
}

impl From<Errno> for SourceError {
    fn from(errno: Errno) -> Self {
        match errno {
            Errno::ACCESS | Errno::PERM => SourceError::Denied,
            Errno::MFILE | Errno::NFILE | Errno::NOMEM => SourceError::Limit,
            Errno::NOENT | Errno::SRCH => SourceError::NoFile,
            _ => SourceError::Ambiguous,
        }
    }
}

impl From<std::io::Error> for SourceError {
    fn from(error: std::io::Error) -> Self {
        if error.kind() == std::io::ErrorKind::FileTooLarge {
            return SourceError::Limit;
        }
        match error.raw_os_error() {
            Some(code) => Errno::from_raw_os_error(code).into(),
            None => SourceError::Ambiguous,
        }
    }
}

/// What must stay the same from the lookup until the file was read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Identity {
    device: u64,
    inode: u64,
    size: u64,
    inner_pid: u32,
}

pub struct Source {
    /// Open for reading only: this is what the reader gets.
    pub file: OwnedFd,
    task: OwnedFd,
    identity: Identity,
}

/// The shared writable mapping of the file.
#[derive(Debug, PartialEq, Eq)]
struct Mapping {
    directory: String,
    device: (u32, u32),
    inode: u64,
    length: u64,
}

pub fn open(proc_root: &Path, owner: Owner) -> Result<Source, SourceError> {
    let proc = rustix::fs::open(proc_root, DIRECTORY, Mode::empty())?;
    let task = openat(&proc, owner.pid.to_string(), DIRECTORY, Mode::empty())?;
    let (file, identity) = locate(task.as_fd(), owner)?;
    Ok(Source {
        file,
        task,
        identity,
    })
}

impl Source {
    /// Looks the file up again: a reading counts only if nothing changed meanwhile.
    pub fn verify(&self, owner: Owner) -> Result<(), SourceError> {
        let (_, identity) = locate(self.task.as_fd(), owner)?;
        if identity == self.identity {
            Ok(())
        } else {
            Err(SourceError::Ambiguous)
        }
    }
}

/// Checks the process and returns its PID in its own namespace, which names the file.
fn inner_pid(task: BorrowedFd<'_>, owner: Owner) -> Result<u32, SourceError> {
    let stat = procfs::record_at(task, "stat", 16 * 1024)?;
    let java = Some((owner.pid, crate::COMMAND.as_bytes(), owner.start_ticks));
    if procfs::stat_identity(&stat) != java {
        return Err(SourceError::Ambiguous);
    }
    let status = procfs::record_at(task, "status", 16 * 1024)?;
    let uids = status
        .split(|&b| b == b'\n')
        .find_map(|line| line.strip_prefix(b"Uid:"))
        .and_then(|line| std::str::from_utf8(line).ok())
        .ok_or(SourceError::Ambiguous)?;
    let mut uids = uids.split_ascii_whitespace().map(str::parse::<u32>);
    if !(0..4).all(|_| uids.next() == Some(Ok(owner.uid))) {
        return Err(SourceError::Ambiguous);
    }
    match procfs::namespace_pids(&status).as_deref() {
        Some([host, .., inner]) if *host == owner.pid => Ok(*inner),
        Some([host]) if *host == owner.pid => Ok(*host),
        _ => Err(SourceError::Ambiguous),
    }
}

/// The mapping of a line of `maps`, if it can be a PerfData file of process `pid`.
fn mapping(line: &str, pid: &str) -> Option<Mapping> {
    let mut rest = line;
    let mut word = || {
        rest = rest.trim_start();
        let (word, tail) = rest.split_once(' ')?;
        rest = tail;
        Some(word)
    };
    let (start, end) = word()?.split_once('-')?;
    let perms = word()?;
    let offset = word()?;
    let (major, minor) = word()?.split_once(':')?;
    let inode = word()?.parse().ok().filter(|&i| i != 0)?;
    if perms != "rw-s" || u64::from_str_radix(offset, 16) != Ok(0) {
        return None;
    }
    let mut components = rest.trim_start().rsplit('/');
    if components.next() != Some(pid) {
        return None;
    }
    let directory = components.next()?;
    if !directory.starts_with("hsperfdata_") || directory.len() > 255 {
        return None;
    }
    let hex = |text| u64::from_str_radix(text, 16).ok();
    Some(Mapping {
        directory: directory.to_owned(),
        device: (
            u32::from_str_radix(major, 16).ok()?,
            u32::from_str_radix(minor, 16).ok()?,
        ),
        inode,
        length: hex(end)?.checked_sub(hex(start)?)?,
    })
}

/// The one mapping of the file. Two of them leave no way to tell which is meant.
fn find_mapping(task: BorrowedFd<'_>, pid: u32) -> Result<Mapping, SourceError> {
    let maps = procfs::record_at(task, "maps", MAPS_LIMIT)?;
    let pid = pid.to_string();
    let mut found = None;
    for line in maps.split(|&b| b == b'\n') {
        let Ok(line) = std::str::from_utf8(line) else {
            continue;
        };
        if let Some(map) = mapping(line, &pid) {
            if map.length > MAX_BYTES as u64 || found.replace(map).is_some() {
                return Err(SourceError::Ambiguous);
            }
        }
    }
    found.ok_or(SourceError::NoFile)
}

fn private_file(stat: &Stat, owner: Owner, map: &Mapping) -> bool {
    FileType::from_raw_mode(stat.st_mode) == FileType::RegularFile
        && stat.st_uid == owner.uid
        && stat.st_mode & 0o077 == 0
        && stat.st_nlink == 1
        && (major(stat.st_dev), minor(stat.st_dev)) == map.device
        && stat.st_ino == map.inode
        && u64::try_from(stat.st_size)
            .is_ok_and(|size| size >= HEADER_BYTES as u64 && size == map.length)
}

fn locate(task: BorrowedFd<'_>, owner: Owner) -> Result<(OwnedFd, Identity), SourceError> {
    let inner = inner_pid(task, owner)?;
    let map = find_mapping(task, inner)?;

    // only the kernel's link to the root of the process is followed
    let root_flags = OFlags::PATH | OFlags::DIRECTORY | OFlags::CLOEXEC;
    let root = openat(task, "root", root_flags, Mode::empty())?;
    let tmp = openat(&root, "tmp", DIRECTORY, Mode::empty())?;
    let directory = openat(&tmp, map.directory.as_str(), DIRECTORY, Mode::empty())?;
    let pin_flags = OFlags::PATH | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let pin = openat(&directory, inner.to_string(), pin_flags, Mode::empty())?;

    let holder = fstat(&directory)?;
    if holder.st_uid != owner.uid || holder.st_mode & 0o022 != 0 {
        return Err(SourceError::Ambiguous);
    }
    let pinned = fstat(&pin)?;
    if !private_file(&pinned, owner, &map) {
        return Err(SourceError::Ambiguous);
    }
    // open the very inode that was checked
    let flags = OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NONBLOCK | OFlags::NOCTTY;
    let file = rustix::fs::open(
        format!("/proc/self/fd/{}", pin.as_raw_fd()),
        flags,
        Mode::empty(),
    )?;
    if !private_file(&fstat(&file)?, owner, &map) {
        return Err(SourceError::Ambiguous);
    }
    let identity = Identity {
        device: pinned.st_dev,
        inode: pinned.st_ino,
        size: map.length,
        inner_pid: inner,
    };
    Ok((file, identity))
}

#[cfg(test)]
mod tests;
