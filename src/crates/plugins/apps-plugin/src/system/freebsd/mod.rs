// SPDX-License-Identifier: GPL-3.0-or-later
//! FreeBSD, where one call gives all processes with nearly all that is asked about them. Only the arguments and the open
//! files of a process take a call of their own.

use std::{
    io,
    path::Path,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
};

use libc::{c_long, kinfo_proc, rusage, timeval};
use nd_sys::freebsd::{
    descriptors::{self, Descriptor, Kind},
    physical_memory, processes, since_boot, sysctl,
};
use nix::{
    sys::statvfs::statvfs,
    unistd::{SysconfVar, geteuid, sysconf},
};
use rustc_hash::FxHashMap;

use super::{Command, Known, Stat, State, Status, System};
use crate::{
    counters::{Cpu, Effort, Faults, Io, Memory},
    files::Walk,
    options::Files,
};

/// The kernel looks up the path of each open file whenever it is asked, and waits for the file system when it does: see
/// [`descriptors::of_process`]. So only a user who wants it has it.
pub const FILES: Files = Files::No;

/// Times are in microseconds, as the kernel gives them.
const TICKS: u64 = 1_000_000;

pub struct FreeBsd {
    seen: Arc<Mutex<Seen>>,
    uptime: u64,
    page: u64,
    /// The bytes that count for one access to a disk.
    block: u64,
}

/// The processes at the start of the scan, by id.
type Seen = FxHashMap<u32, Process>;

#[derive(Clone, Copy)]
struct Process {
    stat: Stat,
    status: Status,
    io: Io,
}

fn lock(seen: &Mutex<Seen>) -> MutexGuard<'_, Seen> {
    seen.lock().unwrap_or_else(PoisonError::into_inner)
}

fn find(seen: &Mutex<Seen>, id: u32) -> io::Result<Process> {
    let process = lock(seen).get(&id).copied();
    process.ok_or(io::ErrorKind::NotFound.into())
}

/// What the program cannot read without [`RIGHTS`].
pub const GUARDED: &str = "the disk I/O and the open files of other users";

/// What gives the program its rights.
pub const RIGHTS: &str = "to be of root with mode 4750";

/// Whether we may see the files of other users, and the processes too where `security.bsd.see_other_uids` is 0.
pub fn check_rights() -> io::Result<()> {
    if geteuid().is_root() {
        return Ok(());
    }
    Err(io::Error::new(
        io::ErrorKind::PermissionDenied,
        "this does not run as root",
    ))
}

impl FreeBsd {
    /// Neither a host around a container nor the time of virtual machines is known here.
    pub fn new(_prefix: &Path, _guests: bool) -> io::Result<Self> {
        let page = sysconf(SysconfVar::PAGE_SIZE)?.unwrap_or(4096);
        Ok(Self {
            seen: Arc::default(),
            uptime: 0,
            page: number(page),
            block: statvfs("/")?.fragment_size(),
        })
    }

    fn process(&self, record: &kinfo_proc, booted: u64) -> Process {
        let own = &record.ki_rusage;
        Process {
            stat: Stat {
                command: Command::new(&sysctl::text_in(&record.ki_comm)),
                state: state(record),
                parent: u32::try_from(record.ki_ppid).unwrap_or(0),
                kernel: has(record.ki_flag, libc::P_KPROC),
                threads: number(record.ki_numthreads),
                started: microseconds(record.ki_start).saturating_sub(booted),
                own: effort(own),
                children: effort(&record.ki_rusage_ch),
            },
            status: Status {
                user: record.ki_uid,
                // the first one is the effective one
                user_group: record.ki_groups.first().copied().unwrap_or(0),
                memory: Memory {
                    virtual_size: number(record.ki_size),
                    resident: number(record.ki_rssize) * self.page,
                    ..Memory::default()
                },
                ..Status::default()
            },
            io: Io {
                logical_read: number(own.ru_inblock) * self.block,
                logical_written: number(own.ru_oublock) * self.block,
                ..Io::default()
            },
        }
    }
}

/// Negative is nothing.
fn number(value: impl TryInto<u64>) -> u64 {
    value.try_into().unwrap_or(0)
}

fn microseconds(time: timeval) -> u64 {
    number(time.tv_sec) * TICKS + number(time.tv_usec)
}

fn effort(usage: &rusage) -> Effort {
    Effort {
        cpu: Cpu {
            user: microseconds(usage.ru_utime),
            system: microseconds(usage.ru_stime),
            guest: 0,
        },
        faults: Faults {
            minor: number(usage.ru_minflt),
            major: number(usage.ru_majflt),
        },
    }
}

fn has(flags: c_long, flag: libc::c_int) -> bool {
    flags & c_long::from(flag) != 0
}

fn state(record: &kinfo_proc) -> State {
    match record.ki_stat {
        libc::SRUN => State::Running,
        libc::SSLEEP if has(record.ki_tdflags, libc::TDF_SINTR) => State::Sleeping,
        // for a lock of the kernel
        libc::SSLEEP | libc::SLOCK => State::Blocked,
        // a thread of the kernel that has no interrupt to handle
        libc::SWAIT => State::Sleeping,
        libc::SZOMB => State::Zombie,
        libc::SSTOP => State::Stopped,
        _ => State::Other,
    }
}

/// A name that no other file has, and that tells its kind as the links of Linux do.
fn name<'a>(id: u32, file: &Descriptor<'a>, text: &'a mut String) -> &'a [u8] {
    let object = file.object;
    *text = match file.kind {
        Kind::File if !file.path.is_empty() => return file.path,
        Kind::File => format!("other:[{object}]"),
        Kind::Pipe => format!("pipe:[{object:x}]"),
        Kind::Socket if object != 0 => format!("socket:[{object:x}]"),
        Kind::Socket => format!("socket:[{id} {}]", file.number),
        Kind::Other => format!("other:[{id} {}]", file.number),
    };
    text.as_bytes()
}

impl System for FreeBsd {
    const KNOWN: Known = Known {
        guests: false,
        switches: false,
        involuntary_switches: false,
        shared_memory: false,
        swap: false,
        physical_io: false,
        io_calls: false,
        cgroups: false,
        ..Known::ALL
    };

    fn begin_scan(&mut self) -> io::Result<()> {
        // the kernel adds this to the start of a process, and it changes when somebody sets the clock
        let booted = microseconds(sysctl::structure(c"kern.boottime")?);
        let records = processes::records()?;
        self.uptime = number(since_boot().as_micros());
        // the threads that run when there is nothing to do
        let is_idle = |record: &&kinfo_proc| has(record.ki_tdflags, libc::TDF_IDLETD);
        let records = records.iter().filter(|record| !is_idle(record));
        let seen = records.filter_map(|record| {
            let id = u32::try_from(record.ki_pid).ok()?;
            Some((id, self.process(record, booted)))
        });
        *lock(&self.seen) = seen.collect();
        Ok(())
    }

    fn processes(&mut self, ids: &mut Vec<u32>) -> io::Result<()> {
        ids.extend(lock(&self.seen).keys());
        Ok(())
    }

    fn stat(&mut self, id: u32) -> io::Result<Stat> {
        Ok(find(&self.seen, id)?.stat)
    }

    fn status(&mut self, id: u32) -> io::Result<Status> {
        Ok(find(&self.seen, id)?.status)
    }

    fn io_reader(&self) -> impl Fn(&u32) -> io::Result<Io> + Send + Sync + 'static {
        let seen = self.seen.clone();
        move |id| Ok(find(&seen, *id)?.io)
    }

    fn arguments_reader(&self) -> impl Fn(&u32) -> io::Result<Box<[u8]>> + Send + Sync + 'static {
        |id| Ok(processes::arguments(pid(*id)?)?.into())
    }

    fn namespace_ids(&mut self, _id: u32) -> io::Result<Vec<u32>> {
        Ok(Vec::new())
    }

    fn cgroup(&mut self, _id: u32) -> io::Result<Option<&[u8]>> {
        Ok(None)
    }

    fn open_files(&mut self, id: u32, walk: &mut Walk<'_>) -> io::Result<()> {
        let records = descriptors::of_process(pid(id)?)?;
        let mut text = String::new();
        for file in descriptors::in_records(&records) {
            if walk.are_too_many() {
                break;
            }
            walk.found(file.number, 0, name(id, &file, &mut text));
        }
        Ok(())
    }

    fn open_files_limit(&mut self, id: u32) -> io::Result<Option<u64>> {
        descriptors::limit(pid(id)?)
    }

    fn has_proportional_memory(&mut self) -> bool {
        false
    }

    fn proportional_memory_reader(
        &self,
    ) -> impl Fn(&u32) -> io::Result<u64> + Send + Sync + 'static {
        |_| Err(io::ErrorKind::Unsupported.into())
    }

    fn cpu(&mut self) -> io::Result<Option<(Cpu, u64)>> {
        Ok(None)
    }

    fn ticks(&self) -> u64 {
        TICKS
    }

    fn uptime(&self) -> u64 {
        self.uptime
    }

    fn total_memory(&mut self) -> u64 {
        physical_memory()
    }
}

fn pid(id: u32) -> io::Result<i32> {
    i32::try_from(id).map_err(io::Error::other)
}

#[cfg(test)]
mod tests;
