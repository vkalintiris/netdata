// SPDX-License-Identifier: GPL-3.0-or-later
//! macOS, where one call lists all processes, and two more for each tell what it uses. All of them are made when a scan
//! begins. Arguments, paths and open files are asked for on other threads, as they can lead to a file system that does not
//! answer.
//!
//! The kernel tells all of this to root only, so without it only the processes of the same user are there.

use std::{
    io,
    os::unix::ffi::OsStrExt as _,
    path::Path,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::{SystemTime, UNIX_EPOCH},
};

use app_groups::presentable;
use nd_sys::macos::{
    descriptors::{self, Descriptor, Kind},
    parent_and_is_zombie, physical_memory,
    processes::{self, Usage},
};
use nix::unistd::{geteuid, getuid};
use rustc_hash::FxHashMap;

use super::{Command, Known, Stat, State, Status, System};
use crate::{
    aside::Aside,
    counters::{Cpu, Effort, Faults, Io, Memory, Switches},
    files::Walk,
    options::Files,
    own::{is_gone, now},
};

mod bundle;

/// Each file takes a call, which asks its file system. So only a user who wants it has it.
pub const FILES: Files = Files::No;

/// Times are in nanoseconds.
const TICKS: u64 = 1_000_000_000;

/// The process that starts all others.
const LAUNCHD: u32 = 1;

pub struct MacOs {
    seen: Arc<Mutex<Seen>>,
    /// When the scan began: nanoseconds since the epoch, and microseconds of the clock [`now`].
    uptime: u64,
    counted_at: u64,
    descriptors: Aside<u32, io::Result<Vec<Descriptor>>>,
    /// What all processes have open, from the first question for it in a scan on.
    open: Option<FxHashMap<u32, io::Result<Vec<Descriptor>>>>,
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
pub const GUARDED: &str = "the processes of other users, which are left out";

/// What gives the program its rights.
pub const RIGHTS: &str = "to be of root with mode 4750";

pub fn check_rights() -> io::Result<()> {
    if geteuid().is_root() {
        return Ok(());
    }
    Err(io::Error::new(
        io::ErrorKind::PermissionDenied,
        "this does not run as root",
    ))
}

impl MacOs {
    /// Neither a host around a container nor the time of virtual machines is known here.
    pub fn new(_prefix: &Path, _guests: bool) -> io::Result<Self> {
        let read = |id: &u32| descriptors::of_process(pid(*id)?);
        Ok(Self {
            seen: Arc::default(),
            uptime: 0,
            counted_at: 0,
            descriptors: Aside::new("P[appsfiles]", "the open files of processes", read),
            open: None,
        })
    }
}

impl Process {
    fn new(record: &processes::Process, usage: &Usage) -> Self {
        let parent = id_of(record.parent);
        Self {
            stat: Stat {
                command: Command::new(&usage.name),
                state: match record.state {
                    processes::State::Alive if usage.running > 0 => State::Running,
                    processes::State::Alive => State::Sleeping,
                    processes::State::Stopped => State::Stopped,
                    processes::State::Zombie => State::Zombie,
                    processes::State::Starting => State::Other,
                },
                parent,
                kernel: parent == 0 && record.pid.cast_unsigned() != LAUNCHD,
                threads: usage.threads,
                started: record.started * 1000,
                own: Effort {
                    cpu: cpu(usage.user, usage.system),
                    faults: Faults {
                        minor: usage.faults,
                        major: usage.pageins,
                    },
                },
                children: Effort {
                    cpu: cpu(usage.children_user, usage.children_system),
                    faults: Faults {
                        minor: 0,
                        major: usage.children_pageins,
                    },
                },
            },
            status: Status {
                user: record.uid,
                user_group: record.gid,
                memory: Memory {
                    virtual_size: usage.virtual_size,
                    resident: usage.resident,
                    ..Memory::default()
                },
                // the kernel does not tell why a process gave up its processor
                switches: Switches {
                    voluntary: usage.switches,
                    involuntary: 0,
                },
                ..Status::default()
            },
            io: Io {
                logical_read: usage.read,
                logical_written: usage.written,
                ..Io::default()
            },
        }
    }

    /// One that ends, or ended and waits for its parent. It has nothing any more, and nobody can ask what it did. `old`
    /// knows that from the scan before. This must not get lost: the parent will have it too, and then it would count
    /// twice.
    fn zombie(record: &processes::Process, old: Option<Self>) -> Self {
        let nothing = Usage {
            name: record.long_name(),
            ..Usage::default()
        };
        let mut zombie = Self::new(record, &nothing);
        zombie.stat.state = State::Zombie;
        if let Some(old) = old {
            (zombie.stat.command, zombie.stat.own) = (old.stat.command, old.stat.own);
            zombie.stat.children = old.stat.children;
            (zombie.status.switches, zombie.io) = (old.status.switches, old.io);
        }
        zombie
    }
}

fn cpu(user: u64, system: u64) -> Cpu {
    Cpu {
        user,
        system,
        guest: 0,
    }
}

fn id_of(pid: i32) -> u32 {
    u32::try_from(pid).unwrap_or(0)
}

fn pid(id: u32) -> io::Result<i32> {
    i32::try_from(id).map_err(io::Error::other)
}

/// The path of a program. Some of the system are told only as they were started.
fn path(id: u32) -> Option<Vec<u8>> {
    let pid = pid(id).ok()?;
    let path = processes::path(pid).map(|path| path.as_os_str().as_bytes().to_vec());
    let path = path.or_else(|_| processes::with_arguments(pid, |found| found.path.to_vec()));
    path.ok().filter(|path| path.starts_with(b"/"))
}

/// A name that no other file has, and that tells its kind as the links of Linux do.
fn name(id: u32, file: &Descriptor) -> String {
    match file.kind {
        Kind::File { device, inode } => format!("/{device}/{inode}"),
        Kind::Pipe(object) => format!("pipe:[{object:x}]"),
        Kind::Socket(object) => format!("socket:[{object:x}]"),
        Kind::Other => format!("other:[{id} {}]", file.number),
    }
}

impl System for MacOs {
    const KNOWN: Known = Known {
        guests: false,
        involuntary_switches: false,
        shared_memory: false,
        swap: false,
        physical_io: false,
        io_calls: false,
        io_can_hang: false,
        cgroups: false,
        children_minor_faults: false,
        files_limit: false,
        program_groups: true,
        ..Known::ALL
    };

    fn begin_scan(&mut self) -> io::Result<()> {
        let mut records = processes::all()?;
        self.counted_at = now();
        let clock = SystemTime::now().duration_since(UNIX_EPOCH);
        self.uptime = clock.map_or(0, |clock| clock.as_nanos() as u64);
        self.open = None;
        // Parents before their children. So a child that ends meanwhile was not yet in the counters of its parent, or is
        // found ended itself; it is never in both.
        records.sort_by_key(|record| record.started);

        let mut seen = lock(&self.seen);
        let old = std::mem::take(&mut *seen);
        for record in records {
            let id = id_of(record.pid);
            // One with much memory needs milliseconds to end. It has no usage any more then, and is not yet called a zombie.
            let has_ended = |error: &io::Error| {
                record.state == processes::State::Zombie
                    || is_gone(error) && parent_and_is_zombie(record.pid).is_some()
            };
            let process = match processes::usage(record.pid) {
                Ok(usage) => Process::new(&record, &usage),
                Err(error) if has_ended(&error) => {
                    let old = old.get(&id).copied();
                    let started = record.started * 1000;
                    Process::zombie(&record, old.filter(|old| old.stat.started == started))
                }
                // it is gone, or not ours to see
                Err(_) => continue,
            };
            seen.insert(id, process);
        }
        Ok(())
    }

    fn counted_at(&self) -> u64 {
        self.counted_at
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

    fn group_reader(&self) -> impl Fn(&u32) -> Option<Box<str>> + Send + Sync + 'static {
        |id| {
            let path = path(*id).filter(|_| *id != LAUNCHD)?;
            presentable(bundle::group_of(&path)?)
        }
    }

    /// Here an ordinary user cannot read the arguments of others, so this program does not show them to him.
    fn caller_may_see_arguments(&self, user: u32) -> bool {
        let caller = getuid();
        caller.is_root() || caller.as_raw() == user
    }

    fn namespace_ids(&mut self, _id: u32) -> io::Result<Vec<u32>> {
        Ok(Vec::new())
    }

    fn cgroup(&mut self, _id: u32) -> io::Result<Option<&[u8]>> {
        Ok(None)
    }

    fn open_files(&mut self, id: u32, walk: &mut Walk<'_>) -> io::Result<()> {
        let open = self.open.get_or_insert_with(|| {
            // all at once, since each round of questions starts a thread
            let ids: Vec<u32> = lock(&self.seen).keys().copied().collect();
            let answers = self.descriptors.ask(ids.clone()).into_iter();
            let late = || Err(io::ErrorKind::TimedOut.into());
            let answers = answers.map(|answer| answer.unwrap_or_else(late));
            ids.into_iter().zip(answers).collect()
        });
        let open = open.remove(&id).ok_or(io::ErrorKind::NotFound)?;
        for file in open? {
            if walk.are_too_many() {
                break;
            }
            walk.found(file.number, 0, name(id, &file).as_bytes());
        }
        Ok(())
    }

    fn open_files_limit(&mut self, _id: u32) -> io::Result<Option<u64>> {
        Ok(None)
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

    /// On the clock that dates the start of processes, which somebody can set.
    fn uptime(&self) -> u64 {
        self.uptime
    }

    fn total_memory(&mut self) -> u64 {
        physical_memory()
    }
}

#[cfg(test)]
mod tests;
