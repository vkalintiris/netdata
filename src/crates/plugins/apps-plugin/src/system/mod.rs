// SPDX-License-Identifier: GPL-3.0-or-later
//! What the plugin asks an operating system, with one module for each that can answer.
//!
//! A scan begins with [`System::begin_scan`]. A system that gives all processes at once takes them there and answers the
//! rest from that; one with a file for each process reads the file when it is asked for.

use std::{io, ops::Deref};

use crate::{
    counters::{Cpu, Effort, Io, Memory, Switches},
    files::Walk,
};

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
pub use linux::{FILES, Linux as Host, RIGHTS, check_rights};
#[cfg(target_os = "freebsd")]
mod freebsd;
#[cfg(target_os = "freebsd")]
pub use freebsd::{FILES, FreeBsd as Host, RIGHTS, check_rights};

#[cfg(test)]
pub mod fake;

/// What a process does now.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum State {
    Running,
    #[default]
    Sleeping,
    /// Waits for a disk or the like, and cannot be interrupted.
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
    /// No system has longer ones.
    const MAX: usize = 64;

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
    /// In ticks since the system started. Tells two processes apart that had the same id.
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
}

/// What a system tells at all, besides what all of them do. Charts and columns about the rest are not there.
#[derive(Clone, Copy, Debug)]
pub struct Known {
    /// The time of virtual machines.
    pub guests: bool,
    pub switches: bool,
    pub shared_memory: bool,
    pub swap: bool,
    pub physical_io: bool,
    pub io_calls: bool,
    /// And so containers and services, which the daemon knows by them.
    pub cgroups: bool,
}

impl Known {
    #[cfg(any(target_os = "linux", test))]
    pub const ALL: Self = Self {
        guests: true,
        switches: true,
        shared_memory: true,
        swap: true,
        physical_io: true,
        io_calls: true,
        cgroups: true,
    };
}

/// Any error about one process means that it ended, or that it is not for us to see.
pub trait System {
    const KNOWN: Known;

    fn begin_scan(&mut self) -> io::Result<()>;

    /// The ids of all processes, into an empty list.
    fn processes(&mut self, ids: &mut Vec<u32>) -> io::Result<()>;

    fn stat(&mut self, id: u32) -> io::Result<Stat>;
    fn status(&mut self, id: u32) -> io::Result<Status>;

    /// Reads what a process did with files and disks. Old kernels let the reader wait while the process starts another
    /// program, and that can be a file whose server never answers. So this is to be called on another thread, like all that
    /// is named `reader`.
    fn io_reader(&self) -> impl Fn(&u32) -> io::Result<Io> + Send + Sync + 'static;

    /// Reads the arguments of a process, each with a zero byte at its end. They are in the memory of the process, which can
    /// be such a file too.
    fn arguments_reader(&self) -> impl Fn(&u32) -> io::Result<Box<[u8]>> + Send + Sync + 'static;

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
    /// Ticks since the system started, when the scan began.
    fn uptime(&self) -> u64;
    /// Bytes; zero when it is not known.
    fn total_memory(&mut self) -> u64;
}
