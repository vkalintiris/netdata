// SPDX-License-Identifier: GPL-3.0-or-later
//! What the plugin asks an operating system, with one module for each that can answer.
//!
//! A scan begins with [`System::begin_scan`]. A system that gives all processes at once takes them there and answers the
//! rest from that; one with a file for each process reads the file when it is asked for.

use std::{io, ops::Deref, sync::Arc};

use crate::{
    counters::{Cpu, Effort, Io, Memory, Switches},
    files::Walk,
    own::now,
};

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
pub use linux::{FILES, GUARDED, Linux as Host, RIGHTS, check_rights};
#[cfg(target_os = "freebsd")]
mod freebsd;
#[cfg(target_os = "freebsd")]
pub use freebsd::{FILES, FreeBsd as Host, GUARDED, RIGHTS, check_rights};
#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "macos")]
pub use macos::{FILES, GUARDED, MacOs as Host, RIGHTS, check_rights};
#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub use windows::{FILES, GUARDED, RIGHTS, Windows as Host, check_rights};

#[cfg(test)]
pub mod fake;

/// What a process does now.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[cfg_attr(windows, allow(dead_code, reason = "Windows does not tell it"))]
pub enum State {
    Running,
    #[default]
    Sleeping,
    /// Waits for a disk or the like, and cannot be interrupted.
    #[cfg_attr(target_os = "macos", allow(dead_code, reason = "it does not tell"))]
    Blocked,
    Zombie,
    Stopped,
    /// No chart shows it.
    Other,
}

/// The name that the kernel has for a process. It is short, and a copy of it outlives the buffer of the system.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Command {
    bytes: [u8; Self::MAX],
    length: usize,
}

impl Command {
    /// Linux, FreeBSD and macOS have no longer ones. On Windows it is the name of a file, which can be longer.
    const MAX: usize = if cfg!(windows) { 256 } else { 64 };

    /// Cuts what is longer.
    pub fn new(name: &[u8]) -> Self {
        let mut bytes = [0; Self::MAX];
        let mut length = 0;
        for (to, from) in bytes.iter_mut().zip(name) {
            *to = *from;
            length += 1;
        }
        Self { bytes, length }
    }
}

impl Deref for Command {
    type Target = [u8];

    fn deref(&self) -> &[u8] {
        self.bytes.get(..self.length).unwrap_or_default()
    }
}

/// Who a process is, and what it did so far.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Stat {
    /// It may be cut.
    pub command: Command,
    pub state: State,
    /// Zero without one.
    pub parent: u32,
    /// Made by the kernel, and no program.
    pub kernel: bool,
    pub threads: u64,
    /// In ticks of the clock of [`System::uptime`]. Tells two processes apart that had the same id.
    pub started: u64,
    pub own: Effort,
    pub children: Effort,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Status {
    /// The ids that decide what the process may do.
    pub user: u32,
    pub user_group: u32,
    pub memory: Memory,
    pub switches: Switches,
    /// How many handles it has open, of files and all else. Zero where open files are followed instead.
    pub handles: u64,
}

/// What people call a process, which can say more than the name of its program.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Title {
    pub text: Arc<str>,
    /// It is that of a service which runs in the process. Else the program says it of itself.
    pub is_service: bool,
}

/// What a system tells at all, besides what all of them do. Charts and columns about the rest are not there.
#[derive(Clone, Copy, Debug)]
pub struct Known {
    /// The time of virtual machines.
    pub guests: bool,
    pub switches: bool,
    /// Those that the process did not want, apart from the others. Without this the others are all.
    pub involuntary_switches: bool,
    pub shared_memory: bool,
    pub swap: bool,
    /// In place of the swap of a process, what it was promised, in memory or in page files, and shares with nobody.
    pub swap_is_committed: bool,
    pub physical_io: bool,
    pub io_calls: bool,
    /// Who asks what a process read and wrote may wait forever.
    pub io_can_hang: bool,
    /// And so containers and services, which the daemon knows by them.
    pub cgroups: bool,
    /// What a process is doing now.
    pub states: bool,
    /// What ended children did is added to their parent.
    pub children: bool,
    /// Also their page faults for which no disk was read.
    pub children_minor_faults: bool,
    /// Page faults for which a disk was read.
    pub major_faults: bool,
    /// Users are in groups, and both have numbers that people know.
    pub user_groups: bool,
    /// The resident memory is only what no other process shares.
    pub resident_is_private: bool,
    /// Only the number of all handles, and not which files are open.
    pub handles: bool,
    /// How many files each process may have open.
    pub files_limit: bool,
    /// See [`Title`].
    pub titles: bool,
    /// See [`System::group_reader`].
    pub program_groups: bool,
}

impl Known {
    /// All that Linux tells.
    #[cfg(any(unix, test))]
    pub const ALL: Self = Self {
        guests: true,
        switches: true,
        involuntary_switches: true,
        shared_memory: true,
        swap: true,
        swap_is_committed: false,
        physical_io: true,
        io_calls: true,
        io_can_hang: true,
        cgroups: true,
        states: true,
        children: true,
        children_minor_faults: true,
        major_faults: true,
        user_groups: true,
        resident_is_private: false,
        handles: false,
        files_limit: true,
        titles: false,
        program_groups: false,
    };

    /// All that Windows tells.
    #[cfg(any(windows, test))]
    pub const WINDOWS: Self = Self {
        guests: false,
        switches: false,
        involuntary_switches: false,
        shared_memory: false,
        swap: true,
        swap_is_committed: true,
        physical_io: false,
        io_calls: true,
        io_can_hang: false,
        cgroups: false,
        states: false,
        children: false,
        children_minor_faults: false,
        major_faults: false,
        user_groups: false,
        resident_is_private: true,
        handles: true,
        files_limit: false,
        titles: true,
        program_groups: false,
    };
}

/// Any error about one process means that it ended, or that it is not for us to see.
pub trait System {
    const KNOWN: Known;

    fn begin_scan(&mut self) -> io::Result<()>;

    /// When the counters that are asked for now were taken, on the clock [`now`]. A system that takes all at once says when it
    /// did that, however long the scan goes on since then.
    fn counted_at(&self) -> u64 {
        now()
    }

    /// The ids of all processes, into an empty list.
    fn processes(&mut self, ids: &mut Vec<u32>) -> io::Result<()>;

    fn stat(&mut self, id: u32) -> io::Result<Stat>;
    fn status(&mut self, id: u32) -> io::Result<Status>;

    /// None where the system knows no more than the name of the program.
    fn title(&mut self, _id: u32) -> Option<Title> {
        None
    }

    /// Reads what a process did with files and disks. Old kernels let the reader wait while the process starts another
    /// program, and that can be a file whose server never answers. So this is to be called on another thread, like all that
    /// is named `reader`.
    fn io_reader(&self) -> impl Fn(&u32) -> io::Result<Io> + Send + Sync + 'static;

    /// Reads the arguments of a process, each with a zero byte at its end. They are in the memory of the process, which can
    /// be such a file too.
    fn arguments_reader(&self) -> impl Fn(&u32) -> io::Result<Box<[u8]>> + Send + Sync + 'static;

    /// Reads the name of the group of a process that nothing else puts in one, where the place of its program says more than
    /// its own name. None for one that is shown by its name.
    fn group_reader(&self) -> impl Fn(&u32) -> Option<Box<str>> + Send + Sync + 'static {
        |_| None
    }

    /// Whether who started us could read the arguments of processes of this user himself. Those who call the Function are
    /// asked for their rights by the daemon.
    fn caller_may_see_arguments(&self, _user: u32) -> bool {
        true
    }

    /// The ids of a process from the namespace of the system down to its own. Empty where nobody can tell.
    #[cfg_attr(not(target_os = "linux"), allow(dead_code, reason = "for Java"))]
    fn namespace_ids(&mut self, id: u32) -> io::Result<Vec<u32>>;

    /// None where processes are not in groups of the kernel.
    fn cgroup(&mut self, id: u32) -> io::Result<Option<&[u8]>>;

    /// Tells `walk` of each open file.
    fn open_files(&mut self, id: u32, walk: &mut Walk<'_>) -> io::Result<()>;

    /// How many files it may have open; None without a limit.
    fn open_files_limit(&mut self, id: u32) -> io::Result<Option<u64>>;

    /// Whether [`Self::proportional_memory_reader`] can be asked at all.
    fn has_proportional_memory(&mut self) -> bool;

    /// Reads the memory in bytes where each shared page is divided by those that share it. Costs much more than the rest, and
    /// waits as the reader of [`Self::io_reader`] does.
    fn proportional_memory_reader(
        &self,
    ) -> impl Fn(&u32) -> io::Result<u64> + Send + Sync + 'static;

    /// Ticks that all processors together spent on processes since the system started, and how many processors there are.
    /// None where the times of processes are more exact than this, so that it cannot correct them.
    fn cpu(&mut self) -> io::Result<Option<(Cpu, u64)>>;

    /// Ticks in a second.
    fn ticks(&self) -> u64;
    /// Ticks when the scan began, on the clock that dates the start of processes: since the system started, or since any
    /// other time.
    fn uptime(&self) -> u64;
    /// Bytes; zero when it is not known.
    fn total_memory(&mut self) -> u64;
}
