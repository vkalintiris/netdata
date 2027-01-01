// SPDX-License-Identifier: GPL-3.0-or-later
//! Linux, where each process is a directory of `/proc`.
//!
//! This runs for every process every second, so files are read with one call into one buffer: the kernel makes the
//! text of such a file whole when it is read first, and gives all that fits.

use std::{
    ffi::CStr,
    fs::File,
    io::{self, Read as _, Write as _},
    mem::MaybeUninit,
    os::fd::{AsFd, OwnedFd},
    path::{Path, PathBuf},
    sync::Arc,
};

use nix::{
    time::{ClockId, clock_gettime},
    unistd::{SysconfVar, sysconf},
};
use rustix::fs::{CWD, Mode, OFlags, RawDir, openat, readlinkat_raw};

use super::{Known, Stat, Status, System};
use crate::{
    counters::{Cpu, Io, NANOSECONDS},
    files::Walk,
    options::Files,
};

mod parse;

/// Whether open files are followed unless the user says otherwise.
pub const FILES: Files = Files::Auto;

/// How files are opened.
const READ: OFlags = OFlags::RDONLY
    .union(OFlags::NOFOLLOW)
    .union(OFlags::CLOEXEC);
/// The most that is read of a file. Only arguments can be longer, and they are cut.
const FILE_MAX: usize = 64 * 1024;
/// Enough for files with some lines of names and numbers.
const SMALL: usize = 4096;
/// Entries of a directory that are listed with one call.
const LIST: usize = 32 * 1024;
const LINK_MAX: usize = 4096;
/// Scans after which the processors are counted again, as some can be added to a running system.
const RECOUNT: u32 = 60;

/// `/proc`, or that of the host when it is mounted elsewhere.
pub struct Linux {
    proc: Arc<OwnedFd>,
    text: Vec<u8>,
    list: Vec<MaybeUninit<u8>>,
    link: Vec<MaybeUninit<u8>>,
    guests: bool,
    ticks: u64,
    uptime: u64,
    processors: u64,
    until_recount: u32,
}

/// A path of the host, which `prefix` leads to when we are in a container.
fn under(prefix: &Path, path: &str) -> PathBuf {
    if prefix.as_os_str().is_empty() {
        path.into()
    } else {
        prefix.join(path.trim_start_matches('/'))
    }
}

/// `PID/file` with its end, in a small buffer.
struct Name {
    bytes: [u8; 40],
}

impl Name {
    fn of(id: u32, file: &str) -> Self {
        let mut bytes = [0; 40];
        // the last byte stays zero. All names are shorter: see the callers
        if let Some(room) = bytes.get_mut(..39) {
            let mut rest = room;
            let mut digits = itoa::Buffer::new();
            let _ = rest
                .write_all(digits.format(id).as_bytes())
                .and_then(|()| rest.write_all(b"/"))
                .and_then(|()| rest.write_all(file.as_bytes()));
        }
        Self { bytes }
    }

    fn as_c(&self) -> &CStr {
        CStr::from_bytes_until_nul(&self.bytes).unwrap_or_default()
    }
}

fn number(name: &CStr) -> Option<u32> {
    let mut value: u32 = 0;
    let bytes = name.to_bytes();
    for byte in bytes {
        let digit = byte.wrapping_sub(b'0');
        if digit > 9 {
            return None;
        }
        value = value.checked_mul(10)?.checked_add(u32::from(digit))?;
    }
    (!bytes.is_empty()).then_some(value)
}

fn malformed() -> io::Error {
    io::Error::from(io::ErrorKind::InvalidData)
}

/// Reads until the buffer is full or the file ends. What a file of `/proc` has comes with the first call.
fn read<'a>(proc: &OwnedFd, text: &'a mut [u8], name: &CStr) -> io::Result<&'a [u8]> {
    let file = openat(proc, name, READ, Mode::empty())?;
    let length = rustix::io::read(&file, &mut *text)?;
    Ok(text.get(..length).unwrap_or_default())
}

/// What the program cannot read without [`RIGHTS`].
pub const GUARDED: &str = "the disk I/O and the open files of other users";

/// What gives the program its rights.
pub const RIGHTS: &str =
    "the capabilities cap_dac_read_search and cap_sys_ptrace, or to be of root with mode 4750";

/// Whether we may read what the kernel shows only to the user of a process and to those with special rights.
pub fn check_rights() -> io::Result<()> {
    std::fs::read("/proc/1/io")
        .map(drop)
        .map_err(|error| io::Error::new(error.kind(), format!("cannot read /proc/1/io: {error}")))
}

impl Linux {
    /// `prefix` is where the root of the host is; empty for our own. With `guests` the time of virtual machines is told
    /// apart from that of the user.
    pub fn new(prefix: &Path, guests: bool) -> io::Result<Self> {
        Self::at(&under(prefix, "/proc"), guests)
    }

    fn at(proc: &Path, guests: bool) -> io::Result<Self> {
        let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC;
        let ticks = sysconf(SysconfVar::CLK_TCK).ok().flatten().unwrap_or(100);
        Ok(Self {
            proc: openat(CWD, proc, flags, Mode::empty())?.into(),
            text: vec![0; FILE_MAX],
            list: vec![MaybeUninit::uninit(); LIST],
            link: vec![MaybeUninit::uninit(); LINK_MAX],
            guests,
            ticks: u64::try_from(ticks).unwrap_or(100).max(1),
            uptime: 0,
            processors: 1,
            until_recount: 0,
        })
    }

    fn of_process(&mut self, id: u32, file: &str) -> io::Result<&[u8]> {
        read(&self.proc, &mut self.text, Name::of(id, file).as_c())
    }
}

impl System for Linux {
    const KNOWN: Known = Known::ALL;

    fn begin_scan(&mut self) -> io::Result<()> {
        // the kernel dates the start of processes by this clock, which runs on while the system is suspended
        let now = clock_gettime(ClockId::CLOCK_BOOTTIME)?;
        let nanoseconds = now.tv_sec() as u64 * NANOSECONDS + now.tv_nsec() as u64;
        self.uptime = nanoseconds / (NANOSECONDS / self.ticks).max(1);
        Ok(())
    }

    fn processes(&mut self, ids: &mut Vec<u32>) -> io::Result<()> {
        let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC;
        let directory = openat(&self.proc, c".", flags, Mode::empty())?;
        let mut entries = RawDir::new(directory, &mut self.list);
        while let Some(entry) = entries.next() {
            if let Some(id) = number(entry?.file_name()) {
                ids.push(id);
            }
        }
        Ok(())
    }

    fn stat(&mut self, id: u32) -> io::Result<Stat> {
        let guests = self.guests;
        parse::stat(self.of_process(id, "stat")?, guests).ok_or_else(malformed)
    }

    fn status(&mut self, id: u32) -> io::Result<Status> {
        parse::status(self.of_process(id, "status")?).ok_or_else(malformed)
    }

    fn io_reader(&self) -> impl Fn(&u32) -> io::Result<Io> + Send + Sync + 'static {
        let proc = self.proc.clone();
        move |id| {
            let mut text = [0; SMALL];
            read(&proc, &mut text, Name::of(*id, "io").as_c()).map(parse::io)
        }
    }

    fn arguments_reader(&self) -> impl Fn(&u32) -> io::Result<Box<[u8]>> + Send + Sync + 'static {
        let proc = self.proc.clone();
        move |id| {
            let name = Name::of(*id, "cmdline");
            let file = openat(&proc, name.as_c(), READ, Mode::empty())?;
            let mut arguments = Vec::with_capacity(1024);
            let file = File::from(file).take(FILE_MAX as u64);
            // this can take several calls: when they fail in the middle, the first part still counts
            let result = { file }.read_to_end(&mut arguments);
            if arguments.is_empty() {
                result?;
            }
            Ok(arguments.into())
        }
    }

    fn namespace_ids(&mut self, id: u32) -> io::Result<Vec<u32>> {
        self.of_process(id, "status").map(parse::namespace_ids)
    }

    fn cgroup(&mut self, id: u32) -> io::Result<Option<&[u8]>> {
        let text = self.of_process(id, "cgroup")?;
        // what does not fit could be the line that counts
        if text.len() == FILE_MAX {
            return Err(malformed());
        }
        Ok(parse::cgroup(text))
    }

    fn open_files(&mut self, id: u32, walk: &mut Walk<'_>) -> io::Result<()> {
        let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC;
        let directory = openat(&self.proc, Name::of(id, "fd").as_c(), flags, Mode::empty())?;
        let mut entries = RawDir::new(&directory, &mut self.list);
        while let Some(entry) = entries.next() {
            if walk.are_too_many() {
                break;
            }
            let entry = entry?;
            let Some(file) = number(entry.file_name()) else {
                continue;
            };
            let inode = entry.ino();
            if walk.still_known(file, inode) {
                continue;
            }
            // one that was closed meanwhile is just not there
            let link = readlinkat_raw(directory.as_fd(), entry.file_name(), &mut *self.link);
            if let Ok((target, _)) = link {
                walk.found(file, inode, target);
            }
        }
        Ok(())
    }

    fn open_files_limit(&mut self, id: u32) -> io::Result<Option<u64>> {
        self.of_process(id, "limits").map(parse::open_files_limit)
    }

    fn has_proportional_memory(&mut self) -> bool {
        // our id can be another one in the /proc of the host
        read(&self.proc, &mut self.text, c"self/smaps_rollup").is_ok()
    }

    fn proportional_memory_reader(
        &self,
    ) -> impl Fn(&u32) -> io::Result<u64> + Send + Sync + 'static {
        let proc = self.proc.clone();
        move |id| {
            let mut text = [0; SMALL];
            let text = read(&proc, &mut text, Name::of(*id, "smaps_rollup").as_c())?;
            parse::proportional_memory(text).ok_or_else(malformed)
        }
    }

    fn cpu(&mut self) -> io::Result<Option<(Cpu, u64)>> {
        if self.until_recount == 0 {
            // with hundreds of processors it is longer than the buffer
            let file = openat(
                &self.proc,
                c"stat",
                OFlags::RDONLY | OFlags::CLOEXEC,
                Mode::empty(),
            )?;
            let mut whole = Vec::new();
            File::from(file).read_to_end(&mut whole)?;
            self.processors = parse::processors(&whole).max(1);
            self.until_recount = RECOUNT;
        }
        self.until_recount -= 1;
        // the first line has the sum
        let text = read(
            &self.proc,
            self.text.get_mut(..512).unwrap_or_default(),
            c"stat",
        )?;
        let time = parse::cpu(text, self.guests).ok_or_else(malformed)?;
        Ok(Some((time, self.processors)))
    }

    fn ticks(&self) -> u64 {
        self.ticks
    }

    fn uptime(&self) -> u64 {
        self.uptime
    }

    fn total_memory(&mut self) -> u64 {
        read(&self.proc, &mut self.text, c"meminfo")
            .ok()
            .and_then(parse::total_memory)
            .unwrap_or(0)
    }
}

#[cfg(test)]
mod tests;
