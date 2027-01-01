// SPDX-License-Identifier: GPL-3.0-or-later
//! Windows, where one call gives all processes with nearly all that is asked about them. Who runs a process and what people
//! call it is asked once for each.

use std::{
    io,
    path::Path,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::{SystemTime, UNIX_EPOCH},
};

use nd_sys::windows::{
    self as sys, ProcessList, command_line, enable_debug_privilege, physical_memory, process_path,
    process_user,
};
use rustc_hash::FxHashMap;
use user_names::{UNKNOWN, number_of};

use super::{Command, Known, Stat, State, Status, System, Title};
use crate::{
    counters::{Cpu, Effort, Faults, Io, Memory},
    files::Walk,
    options::Files,
    own::now,
};

mod titles;

use titles::{Program, Titles};

/// Handles are counted, and not followed: to ask what one is can hang, as it does for pipes.
pub const FILES: Files = Files::No;

/// Times are in steps of 100 ns, as Windows gives them.
const TICKS: u64 = 10_000_000;
/// Seconds from 1601, when the clock of Windows begins, to 1970.
const TO_1970: u64 = 11_644_473_600;

/// The kernel itself.
const KERNEL: u32 = 4;

/// `ERROR_NOT_FOUND`: a part of the kernel that looks like a process, as `Registry`.
const NO_ARGUMENTS: i32 = 1168;

pub struct Windows {
    list: ProcessList,
    seen: Arc<Mutex<Seen>>,
    titles: Titles,
    /// When the processes were listed, on the clock of [`System::uptime`] and on that of [`System::counted_at`].
    now: u64,
    counted_at: u64,
}

/// The processes at the start of the scan, by id.
type Seen = FxHashMap<u32, Process>;

struct Process {
    record: sys::Process,
    /// When its parent started, which tells it from another one that got its id later. None when that one is gone.
    parent_started: Option<u64>,
    /// The id of its parent. Zero when another process has that id now.
    parent: u32,
    user: u32,
    program: Program,
    /// All page faults, of which the record has only the last 32 bits.
    faults: u64,
}

fn lock(seen: &Mutex<Seen>) -> MutexGuard<'_, Seen> {
    seen.lock().unwrap_or_else(PoisonError::into_inner)
}

/// What the program cannot read without [`RIGHTS`].
pub const GUARDED: &str = "the users and the arguments of all processes";

/// What gives the program its rights.
pub const RIGHTS: &str =
    "the privilege SeDebugPrivilege, which administrators and the service Netdata have";

/// Whether we may open the processes of others.
pub fn check_rights() -> io::Result<()> {
    enable_debug_privilege()
}

/// 100 ns since 1601 on the clock that dates the start of processes.
fn clock() -> u64 {
    let now = SystemTime::now().duration_since(UNIX_EPOCH);
    now.map_or(0, |now| {
        (now.as_secs() + TO_1970) * TICKS + u64::from(now.subsec_nanos()) / 100
    })
}

impl Process {
    /// `old` is what the scan before knew of the same process, and `parent` the one that has the id of its parent now, with
    /// whether the scan before knew that one.
    fn new(record: sys::Process, old: Option<Self>, parent: Option<(u64, bool)>) -> Self {
        let (parent_started, user, program, faults) = match old {
            Some(old) => {
                let grown = record.page_faults.wrapping_sub(old.record.page_faults);
                (
                    old.parent_started,
                    old.user,
                    old.program,
                    old.faults + u64::from(grown),
                )
            }
            None => {
                // one that was there before is the parent, also when somebody has set the clock back since. The kernel
                // dates itself later than what it starts first
                let is_parent = |(started, known): &(u64, bool)| {
                    *known || *started <= record.started || record.parent == KERNEL
                };
                (
                    parent.filter(is_parent).map(|(started, _)| started),
                    process_user(record.id).map_or(UNKNOWN, |user| number_of(&user)),
                    Program::new(process_path(record.id).ok()),
                    record.page_faults.into(),
                )
            }
        };
        let is_another = parent.is_some_and(|(started, _)| parent_started != Some(started));
        Self {
            parent: if is_another || record.parent == record.id {
                0
            } else {
                record.parent
            },
            record,
            parent_started,
            user,
            program,
            faults,
        }
    }

    fn stat(&self) -> Stat {
        let record = &self.record;
        let name = record.name.strip_suffix(".exe").unwrap_or(&record.name);
        Stat {
            command: Command::new(name.as_bytes()),
            state: State::Other,
            parent: self.parent,
            // all others were started by one
            kernel: record.parent == 0,
            threads: record.threads.into(),
            started: record.started,
            own: Effort {
                cpu: Cpu {
                    user: record.user,
                    system: record.system,
                    guest: 0,
                },
                faults: Faults {
                    minor: self.faults,
                    major: 0,
                },
            },
            children: Effort::default(),
        }
    }

    fn status(&self) -> Status {
        let record = &self.record;
        Status {
            user: self.user,
            memory: Memory {
                virtual_size: record.virtual_size,
                resident: record.private_working_set,
                shared: 0,
                swap: record.committed,
            },
            handles: record.handles.into(),
            ..Status::default()
        }
    }

    fn io(&self) -> Io {
        let record = &self.record;
        Io {
            logical_read: record.read_bytes,
            logical_written: record.written_bytes,
            read_calls: record.read_operations,
            write_calls: record.write_operations,
            ..Io::default()
        }
    }
}

impl Windows {
    /// Neither a host around a container nor the time of virtual machines is known here.
    pub fn new(_prefix: &Path, _guests: bool) -> io::Result<Self> {
        Ok(Self {
            list: ProcessList::default(),
            seen: Arc::default(),
            titles: Titles::default(),
            now: 0,
            counted_at: 0,
        })
    }

    fn of<T>(&self, id: u32, get: impl FnOnce(&Process) -> T) -> io::Result<T> {
        let seen = lock(&self.seen);
        Ok(get(seen.get(&id).ok_or(io::ErrorKind::NotFound)?))
    }
}

impl System for Windows {
    const KNOWN: Known = Known::WINDOWS;

    fn begin_scan(&mut self) -> io::Result<()> {
        let records = self.list.read()?;
        (self.now, self.counted_at) = (clock(), now());
        let mut seen = lock(&self.seen);
        let mut old = std::mem::take(&mut *seen);
        // the first number tells which process has the id, the second whether it had it in the scan before
        let started = |record: &sys::Process| {
            let known = old.get(&record.id);
            let known = known.is_some_and(|known| known.record.started == record.started);
            (record.id, (record.started, known))
        };
        let started: FxHashMap<_, _> = records.iter().map(started).collect();
        // the id 0 stands for the time in which nothing runs
        for record in records.into_iter().filter(|record| record.id != 0) {
            let old = old.remove(&record.id);
            let old = old.filter(|old| old.record.started == record.started);
            let parent = started.get(&record.parent).filter(|_| record.parent != 0);
            seen.insert(record.id, Process::new(record, old, parent.copied()));
        }
        self.titles
            .update(seen.values_mut().map(|process| &mut process.program));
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
        self.of(id, Process::stat)
    }

    fn status(&mut self, id: u32) -> io::Result<Status> {
        self.of(id, Process::status)
    }

    fn title(&mut self, id: u32) -> Option<Title> {
        let service = self.titles.of_service(id);
        service.or_else(|| self.of(id, |process| process.program.title()).ok()?)
    }

    fn io_reader(&self) -> impl Fn(&u32) -> io::Result<Io> + Send + Sync + 'static {
        let seen = self.seen.clone();
        move |id| {
            let seen = lock(&seen);
            Ok(seen.get(id).ok_or(io::ErrorKind::NotFound)?.io())
        }
    }

    fn arguments_reader(&self) -> impl Fn(&u32) -> io::Result<Box<[u8]>> + Send + Sync + 'static {
        |id| match command_line(*id) {
            Ok(line) => Ok(line.into_bytes().into()),
            Err(error) if error.raw_os_error() == Some(NO_ARGUMENTS) => Ok(Box::default()),
            Err(error) => Err(error),
        }
    }

    fn namespace_ids(&mut self, _id: u32) -> io::Result<Vec<u32>> {
        Ok(Vec::new())
    }

    fn cgroup(&mut self, _id: u32) -> io::Result<Option<&[u8]>> {
        Ok(None)
    }

    fn open_files(&mut self, _id: u32, _walk: &mut Walk<'_>) -> io::Result<()> {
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

    fn uptime(&self) -> u64 {
        self.now
    }

    fn total_memory(&mut self) -> u64 {
        physical_memory()
    }
}

#[cfg(test)]
mod tests;
