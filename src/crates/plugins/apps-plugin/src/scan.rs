// SPDX-License-Identifier: GPL-3.0-or-later
//! One look at all processes of the system.
//!
//! 1. The processes that are known are read, parents before their children. So a child that ends in the middle of the
//!    scan was not yet in the counters of its parent, or was found ended itself; it is never in both.
//! 2. The system is asked for all processes, and the new ones are read.
//! 3. What was shown for those that ended is noted at the next ancestor that lives (see [`Settlement`]), and they are
//!    forgotten.
//! 4. What the kernel may be slow to tell is read on other threads: arguments, and what was done with disks.
//! 5. The counters become rates.
//!
//! [`Settlement`]: crate::process::Settlement

use std::{io, sync::Arc};

use app_groups::{AppGroups, Identity, line};
use nix::time::{ClockId, clock_gettime};

use crate::{
    aside::{Aside, Reply},
    cgroups::Cgroups,
    counters::{Counters, Effort, Io},
    files::OpenFiles,
    paths::Paths,
    process::{FilesLimit, Process},
    system::{State, System},
    table::Table,
};

/// Scans after which the arguments of a process are read again, as a program can write into them.
const COMMAND_LINE_EVERY: u64 = 30;
/// The same for its cgroup. It is read in each scan while the process is young, since who starts a container moves the
/// process soon after its start.
const CGROUP_EVERY: u64 = 10;
/// Microseconds after which the limit of open files is read again.
const LIMIT_AGE: u64 = 60_000_000;

/// Microseconds until the files of a process that had too many are looked at again.
const LEFT_OUT: u64 = 600_000_000;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct States {
    pub running: u64,
    pub sleeping: u64,
    pub blocked: u64,
    pub zombie: u64,
    pub stopped: u64,
}

impl States {
    fn count(&mut self, state: State) {
        let count = match state {
            State::Running => &mut self.running,
            State::Sleeping => &mut self.sleeping,
            State::Blocked => &mut self.blocked,
            State::Zombie => &mut self.zombie,
            State::Stopped => &mut self.stopped,
            State::Other => return,
        };
        *count += 1;
    }
}

pub struct Scanner {
    pub table: Table,
    /// None when they are not wanted.
    pub files: Option<OpenFiles>,
    pub cgroups: Cgroups,
    pub states: States,
    /// The number of this scan; the first is one.
    pub number: u64,
    /// How many new processes were seen.
    pub started: u64,
    last: u64,
    ids: Vec<u32>,
    paths: Paths,
    /// None before the first scan.
    arguments: Option<Arguments>,
    io: Option<Aside<u32, io::Result<Io>>>,
    /// Microseconds since the scan before.
    interval: u64,
}

/// Microseconds of a clock that nobody sets.
pub fn now() -> u64 {
    clock_gettime(ClockId::CLOCK_MONOTONIC).map_or(0, |time| {
        time.tv_sec() as u64 * 1_000_000 + time.tv_nsec() as u64 / 1000
    })
}

impl Scanner {
    pub fn new(files: Option<OpenFiles>) -> Self {
        Self {
            table: Table::default(),
            files,
            cgroups: Cgroups::default(),
            states: States::default(),
            number: 0,
            started: 0,
            last: 0,
            ids: Vec::new(),
            paths: Paths::default(),
            arguments: None,
            io: None,
            interval: 0,
        }
    }

    /// Fails only when the system does not list its processes.
    pub fn scan(&mut self, system: &mut impl System, app_groups: &AppGroups) -> io::Result<()> {
        system.begin_scan()?;
        self.number += 1;
        let begun = now();
        self.interval = begun.saturating_sub(self.last);
        let mut reader = Reader {
            app_groups,
            files: self.files.as_mut(),
            cgroups: &mut self.cgroups,
            paths: &mut self.paths,
            due: Vec::new(),
            number: self.number,
            interval: self.interval,
            begun,
            tree_changed: false,
        };
        self.last = begun;

        reader.read_known(system, &mut self.table);
        self.ids.clear();
        system.processes(&mut self.ids)?;
        self.started += reader.read_new(system, &mut self.table, &self.ids);

        let Reader {
            tree_changed, due, ..
        } = reader;
        self.identify(system, due, app_groups);
        self.read_io(system);
        self.remove_ended(tree_changed);
        self.make_rates(system.ticks());
        self.cgroups.forget_unused();
        Ok(())
    }

    /// Finds the names of processes that may have a new one.
    fn identify(&mut self, system: &impl System, due: Vec<Due>, app_groups: &AppGroups) {
        let reader = &mut self.arguments;
        let reader = reader.get_or_insert_with(|| arguments_of(system));
        reader.begin_round();
        self.paths.begin_round();
        let replies = reader.ask(due.iter().map(|due| (due.user, due.id)).collect());
        for (due, reply) in due.into_iter().zip(replies) {
            let Some(process) = self.table.get_mut(due.id) else {
                continue;
            };
            process.unasked = false;
            let command_line = match reply {
                Reply::Answer(Ok(arguments)) => Some(line(arguments)),
                Reply::Answer(Err(error)) => {
                    let logged = &mut process.logged.command_line;
                    log_once(logged, &error, "the arguments", due.id, &due.command);
                    None
                }
                Reply::Silent => {
                    tracing::debug!("no answer about the arguments of the process {}", due.id);
                    process.mute = true;
                    None
                }
                Reply::Unasked => {
                    process.unasked = true;
                    None
                }
            };
            let command_line = match command_line {
                Some(command_line) => command_line,
                // the old ones are those of another program
                None if due.renamed => Box::default(),
                None => continue,
            };
            if due.renamed || process.identity.command_line != command_line {
                name(
                    process,
                    &due.command,
                    &command_line,
                    app_groups,
                    &mut self.paths,
                );
            }
        }
    }

    /// Reads what the processes did with files and disks. All are asked at once, since each hand-over to the thread costs.
    fn read_io(&mut self, system: &impl System) {
        let new = || {
            Aside::new(
                "P[appsio]",
                "the disk usage of processes",
                system.io_reader(),
            )
        };
        let reader = self.io.get_or_insert_with(new);
        reader.begin_round();
        let mut places = Vec::with_capacity(self.table.len());
        let mut questions = Vec::with_capacity(self.table.len());
        for (place, process) in self.table.iter_mut().enumerate() {
            process.io_silent = process.io_silent && reader.is_held_by(process.user);
            if process.scan == self.number && !process.io_silent {
                places.push(place);
                questions.push((process.user, process.id));
            }
        }
        let read_at = now();
        for (place, reply) in places.into_iter().zip(reader.ask(questions)) {
            let Some(process) = self.table.at_mut(place) else {
                continue;
            };
            match reply {
                Reply::Answer(Ok(io)) => process.count_io(io, read_at, self.interval),
                Reply::Answer(Err(error)) => {
                    let (logged, command) = (&mut process.logged.io, &process.identity.command);
                    log_once(logged, &error, "the disk usage", process.id, command);
                }
                Reply::Silent => {
                    tracing::debug!(
                        "no answer about the disk usage of the process {}",
                        process.id
                    );
                    process.io_silent = true;
                }
                Reply::Unasked => {}
            }
        }
    }

    /// Also counts what the processes do now.
    fn make_rates(&mut self, ticks: u64) {
        let first = self.number == 1;
        self.states = States::default();
        for process in self.table.iter_mut() {
            process.rate(ticks);
            // all that they did before we came is not of this interval
            if first {
                process.rates = Counters::default();
            }
            self.states.count(process.state);
        }
    }

    fn remove_ended(&mut self, mut tree_changed: bool) {
        // from the back, so that a parent that ended too hands on what its children left
        for place in (0..self.table.len()).rev() {
            let Some(process) = self.table.at_mut(place) else {
                continue;
            };
            if process.scan == self.number {
                continue;
            }
            tree_changed = true;
            let (shown, parent) = (process.shown(), process.parent);
            if let Some(files) = &mut self.files {
                files.close_all(&mut process.descriptors);
            }
            if let Some(parent) = parent.and_then(|parent| self.table.at_mut(parent)) {
                parent.settlement.child_ended(shown);
            }
        }
        if tree_changed {
            let number = self.number;
            self.table.retain(|process| process.scan == number);
            self.table.arrange();
        }
    }
}

/// A process whose arguments are to be read.
struct Due {
    id: u32,
    user: u32,
    command: Box<[u8]>,
    /// Its old name is of no use, if it has one at all.
    renamed: bool,
}

fn name(
    process: &mut Process,
    command: &[u8],
    command_line: &[u8],
    app_groups: &AppGroups,
    paths: &mut Paths,
) {
    let user = process.user;
    let exists = |path: &[u8]| paths.exists(user, path);
    let identity = Identity::new(command, command_line, &app_groups.interpreters, exists);
    process.manager = app_groups.is_manager(&identity);
    process.identity = Arc::new(identity);
    process.renamed = true;
}

/// Asks for the arguments of processes, by their ids.
pub type Arguments = Aside<u32, io::Result<Box<[u8]>>>;

pub fn arguments_of(system: &impl System) -> Arguments {
    let read = system.arguments_reader();
    Aside::new("P[appsargs]", "the arguments of processes", read)
}

/// Reads processes one after the other.
struct Reader<'a> {
    app_groups: &'a AppGroups,
    files: Option<&'a mut OpenFiles>,
    cgroups: &'a mut Cgroups,
    paths: &'a mut Paths,
    due: Vec<Due>,
    number: u64,
    interval: u64,
    /// When this scan began, in microseconds.
    begun: u64,
    tree_changed: bool,
}

/// What was shown for a process, and where its parent is.
type Ended = (Option<usize>, Effort);

impl Reader<'_> {
    /// Parents come before their children.
    fn read_known(&mut self, system: &mut impl System, table: &mut Table) {
        for place in 0..table.len() {
            let Some(process) = table.at_mut(place) else {
                break;
            };
            let ended = self.read(system, process);
            // its id was given to another process, so that the one we knew ended
            if let Some((parent, shown)) = ended
                && let Some(parent) = parent.and_then(|parent| table.at_mut(parent))
            {
                parent.settlement.child_ended(shown);
            }
            self.limit_files(table);
        }
    }

    /// Adds those of the processes `ids` that are not in the table, and returns how many.
    fn read_new(&mut self, system: &mut impl System, table: &mut Table, ids: &[u32]) -> u64 {
        let mut count = 0;
        for id in ids {
            if *id == 0 || table.has(*id) {
                continue;
            }
            let mut process = Process::new(*id);
            self.read(system, &mut process);
            if process.scan == self.number {
                count += 1;
                self.tree_changed = true;
                table.push(process);
                self.limit_files(table);
            }
        }
        count
    }

    /// Reads all of a process, and marks it with the number of the scan if it is there. When another process has the id
    /// now, `process` becomes that one, and the old one is returned.
    fn read(&mut self, system: &mut impl System, process: &mut Process) -> Option<Ended> {
        let read_at = now();
        let stat = system.stat(process.id).ok()?;
        let status = system.status(process.id).ok()?;
        let command = &*stat.command;

        let mut ended = None;
        if process.first_scan != 0 && process.started != stat.started {
            ended = Some((process.parent, process.shown()));
            if let Some(files) = &mut self.files {
                files.close_all(&mut process.descriptors);
            }
            *process = Process::new(process.id);
            self.tree_changed = true;
        }
        if process.first_scan == 0 {
            process.first_scan = self.number;
            process.started = stat.started;
            process.kernel = stat.kernel;
        }

        let counters = Counters {
            own: stat.own,
            children: stat.children,
            switches: status.switches,
            ..Counters::default()
        };
        process.count(counters, read_at, self.interval);
        if process.parent_id != stat.parent {
            process.parent_id = stat.parent;
            self.tree_changed = true;
        }
        process.state = stat.state;
        process.threads = stat.threads;
        process.uptime = system.uptime().saturating_sub(stat.started) / system.ticks();
        process.user = status.user;
        process.user_group = status.user_group;
        process.memory = status.memory;

        self.identify(process, command);
        self.find_cgroup(system, process);
        // the kernel has none open
        if !stat.kernel {
            self.look_at_files(system, process, command, read_at);
        }
        process.scan = self.number;
        ended
    }

    /// Names what the kernel made, which has no arguments, and notes all others whose name may be another one now.
    fn identify(&mut self, process: &mut Process, command: &[u8]) {
        let new = process.first_scan == self.number;
        let renamed = new || *process.identity.command != *command;
        process.renamed = false;
        if process.kernel {
            // its threads change their names all the time
            if renamed {
                name(process, command, &[], self.app_groups, self.paths);
            }
            return;
        }
        let turn = self.number % COMMAND_LINE_EVERY == u64::from(process.id) % COMMAND_LINE_EVERY;
        if renamed || ((turn || process.unasked) && !process.mute) {
            if process.mute {
                name(process, command, &[], self.app_groups, self.paths);
                return;
            }
            self.due.push(Due {
                id: process.id,
                user: process.user,
                command: command.into(),
                renamed,
            });
        }
    }

    fn find_cgroup(&mut self, system: &mut impl System, process: &mut Process) {
        let age = self.number - process.first_scan;
        let turn = self.number % CGROUP_EVERY == u64::from(process.id) % CGROUP_EVERY;
        if age >= CGROUP_EVERY && !turn {
            return;
        }
        // one that cannot be read, or says nothing, stays where it was
        let Ok(Some(path)) = system.cgroup(process.id) else {
            return;
        };
        if process
            .cgroup
            .as_ref()
            .is_some_and(|known| known.as_bytes() == path)
        {
            return;
        }
        process.cgroup = Some(self.cgroups.path(&String::from_utf8_lossy(path)));
    }

    /// While too many files are open, leaves out the process that has most of them. The files of all others stay known.
    fn limit_files(&mut self, table: &mut Table) {
        let Some(files) = self.files.as_deref_mut() else {
            return;
        };
        while files.are_too_many() {
            let most = table
                .iter_mut()
                .max_by_key(|process| process.descriptors.len());
            let Some(process) = most.filter(|process| process.descriptors.len() > 0) else {
                return;
            };
            leave_out(files, process, self.begun);
        }
    }

    fn look_at_files(
        &mut self,
        system: &mut impl System,
        process: &mut Process,
        command: &[u8],
        now: u64,
    ) {
        let Some(files) = self.files.as_deref_mut() else {
            return;
        };
        if process.files_from > now {
            return;
        }
        let id = process.id;
        let mut walk = files.walk(&mut process.descriptors);
        let result = system.open_files(id, &mut walk);
        let too_many = walk.are_too_many();
        drop(walk);
        if too_many {
            leave_out(files, process, now);
            return;
        }
        if let Err(error) = result {
            log_once(
                &mut process.logged.files,
                &error,
                "the open files",
                id,
                command,
            );
            process.files_limit = FilesLimit::default();
            return;
        }

        look_at_limit(system, process, command, now);
    }
}

/// How near the process is to the most files that it may have open. The limit is read from time to time, and in each scan
/// when it is near.
fn look_at_limit(system: &mut impl System, process: &mut Process, command: &[u8], now: u64) {
    let id = process.id;
    let open = process.descriptors.counts.sum();
    let known = process.files_limit;
    let near = known.limit.is_some_and(|limit| open >= limit / 2);
    if known.read_at == 0 || near || now.saturating_sub(known.read_at) >= LIMIT_AGE {
        match system.open_files_limit(id) {
            Ok(limit) => {
                process.files_limit.limit = limit.filter(|limit| *limit > 1);
                // the first time, so that not all of them are read again in the same second
                let early = match known.read_at {
                    0 => u64::from(id) * 1_000_000 % LIMIT_AGE,
                    _ => 0,
                };
                process.files_limit.read_at = now.saturating_sub(early).max(1);
            }
            Err(error) => {
                let logged = &mut process.logged.limits;
                log_once(logged, &error, "the limits", id, command);
            }
        }
    }
    let limit = process.files_limit.limit;
    process.files_limit.percent = limit.map_or(0.0, |limit| open as f64 * 100.0 / limit as f64);
}

/// Forgets the files of a process for some time.
fn leave_out(files: &mut OpenFiles, process: &mut Process, now: u64) {
    if !files.limit_logged {
        files.limit_logged = true;
        tracing::warn!(
            "more than {} files are open. Those of the process with the most of them are not counted for {} minutes, now \
             of {} ({}); this is logged only once. The option 'with-files' counts them always",
            files.most,
            LEFT_OUT / 60_000_000,
            process.id,
            String::from_utf8_lossy(&process.identity.command)
        );
    }
    files.close_all(&mut process.descriptors);
    process.files_limit = FilesLimit::default();
    process.files_from = now + LEFT_OUT;
}

/// A process that ended is no failure.
fn log_once(logged: &mut bool, error: &io::Error, what: &str, id: u32, command: &[u8]) {
    let ended = error.kind() == io::ErrorKind::NotFound
        || error.raw_os_error() == Some(nix::errno::Errno::ESRCH as i32);
    if *logged || ended {
        return;
    }
    *logged = true;
    let command = String::from_utf8_lossy(command);
    if error.kind() == io::ErrorKind::PermissionDenied {
        // without the rights for one there are none for hundreds, which was said at the start
        tracing::debug!("cannot read {what} of the process {id} ({command}): {error}");
    } else {
        tracing::info!("cannot read {what} of the process {id} ({command}): {error}");
    }
}

#[cfg(test)]
#[path = "scan_tests.rs"]
mod tests;
