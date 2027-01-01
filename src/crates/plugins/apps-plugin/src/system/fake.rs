// SPDX-License-Identifier: GPL-3.0-or-later
//! A system made up by tests.

use std::{
    collections::BTreeMap,
    io,
    sync::{Arc, Mutex},
};

use super::{Command, Known, Stat, State, Status, System, Title};
use crate::{
    counters::{Cpu, Effort, Io},
    files::Walk,
    own::now,
};

#[derive(Clone, Default)]
pub struct FakeProcess {
    pub command: String,
    pub command_line: String,
    /// While this is locked, who asks for the arguments waits.
    pub arguments_held: Option<Arc<Mutex<()>>>,
    /// While this is locked, it starts another program, and who asks for its `io` or its memory waits.
    pub starting: Option<Arc<Mutex<()>>>,
    pub cgroup: String,
    pub parent: u32,
    pub kernel: bool,
    pub started: u64,
    pub state: State,
    pub own: Effort,
    pub children: Effort,
    pub status: Status,
    pub io: Option<Io>,
    pub files: Vec<String>,
    pub limit: Option<u64>,
    pub proportional: Option<u64>,
    pub title: Option<Title>,
    pub group: Option<Box<str>>,
    /// While this is locked, who asks for the group waits.
    pub group_held: Option<Arc<Mutex<()>>>,
}

#[derive(Default)]
pub struct Fake {
    pub processes: BTreeMap<u32, FakeProcess>,
    /// Set when all counters are taken at once.
    pub counted_at: Option<u64>,
    /// Which processes were asked for their proportional memory.
    pub asked: Arc<Mutex<Vec<u32>>>,
    /// The same for their ids in namespaces.
    #[cfg_attr(not(target_os = "linux"), allow(dead_code, reason = "for Java"))]
    pub asked_ids: Vec<u32>,
    /// The processes at the start of the scan, for the readers on other threads.
    seen: Arc<Mutex<BTreeMap<u32, FakeProcess>>>,
}

impl Fake {
    /// What the kernel keeps of a name.
    const CUT: usize = if cfg!(target_os = "macos") { 31 } else { 15 };

    /// Adds a process whose arguments are only its name.
    pub fn start(&mut self, id: u32, parent: u32, command: &str) -> &mut FakeProcess {
        let process = FakeProcess {
            command: command.chars().take(Self::CUT).collect(),
            command_line: command.into(),
            parent,
            started: 1,
            ..FakeProcess::default()
        };
        self.processes.insert(id, process);
        self.at(id)
    }

    pub fn at(&mut self, id: u32) -> &mut FakeProcess {
        self.processes.get_mut(&id).unwrap()
    }

    fn get(&self, id: u32) -> io::Result<&FakeProcess> {
        self.processes
            .get(&id)
            .ok_or(io::ErrorKind::NotFound.into())
    }
}

impl System for Fake {
    const KNOWN: Known = Known {
        program_groups: true,
        ..Known::ALL
    };

    fn begin_scan(&mut self) -> io::Result<()> {
        *self.seen.lock().unwrap() = self.processes.clone();
        Ok(())
    }

    fn counted_at(&self) -> u64 {
        self.counted_at.unwrap_or_else(now)
    }

    fn processes(&mut self, ids: &mut Vec<u32>) -> io::Result<()> {
        ids.extend(self.processes.keys());
        Ok(())
    }

    fn stat(&mut self, id: u32) -> io::Result<Stat> {
        let process = self.get(id)?;
        Ok(Stat {
            command: Command::new(process.command.as_bytes()),
            state: process.state,
            parent: process.parent,
            kernel: process.kernel,
            threads: 1,
            started: process.started,
            own: process.own,
            children: process.children,
        })
    }

    fn status(&mut self, id: u32) -> io::Result<Status> {
        Ok(self.get(id)?.status)
    }

    fn title(&mut self, id: u32) -> Option<Title> {
        self.get(id).ok()?.title.clone()
    }

    fn io_reader(&self) -> impl Fn(&u32) -> io::Result<Io> + Send + Sync + 'static {
        let seen = self.seen.clone();
        move |id| {
            let process = seen.lock().unwrap().get(id).cloned();
            let process = process.ok_or(io::ErrorKind::NotFound)?;
            if let Some(starting) = process.starting {
                drop(starting.lock());
            }
            process.io.ok_or(io::ErrorKind::PermissionDenied.into())
        }
    }

    fn arguments_reader(&self) -> impl Fn(&u32) -> io::Result<Box<[u8]>> + Send + Sync + 'static {
        let seen = self.seen.clone();
        move |id| {
            let process = seen.lock().unwrap().get(id).cloned();
            let process = process.ok_or(io::ErrorKind::NotFound)?;
            if let Some(held) = process.arguments_held {
                drop(held.lock());
            }
            Ok(process.command_line.into_bytes().into())
        }
    }

    fn group_reader(&self) -> impl Fn(&u32) -> Option<Box<str>> + Send + Sync + 'static {
        let seen = self.seen.clone();
        move |id| {
            let process = seen.lock().unwrap().get(id).cloned()?;
            if let Some(held) = process.group_held {
                drop(held.lock());
            }
            process.group
        }
    }

    fn namespace_ids(&mut self, id: u32) -> io::Result<Vec<u32>> {
        self.asked_ids.push(id);
        Ok(vec![id, 1])
    }

    fn cgroup(&mut self, id: u32) -> io::Result<Option<&[u8]>> {
        Ok(Some(self.get(id)?.cgroup.as_bytes()).filter(|path| !path.is_empty()))
    }

    fn open_files(&mut self, id: u32, walk: &mut Walk<'_>) -> io::Result<()> {
        for (number, name) in (0..).zip(&self.get(id)?.files) {
            walk.found(number, 1, name.as_bytes());
        }
        Ok(())
    }

    fn open_files_limit(&mut self, id: u32) -> io::Result<Option<u64>> {
        Ok(self.get(id)?.limit)
    }

    fn has_proportional_memory(&mut self) -> bool {
        true
    }

    fn proportional_memory_reader(
        &self,
    ) -> impl Fn(&u32) -> io::Result<u64> + Send + Sync + 'static {
        let (seen, asked) = (self.seen.clone(), self.asked.clone());
        move |id| {
            asked.lock().unwrap().push(*id);
            let process = seen.lock().unwrap().get(id).cloned();
            let process = process.ok_or(io::ErrorKind::NotFound)?;
            if let Some(starting) = process.starting {
                drop(starting.lock());
            }
            let memory = process.proportional;
            memory.ok_or(io::ErrorKind::PermissionDenied.into())
        }
    }

    fn cpu(&mut self) -> io::Result<Option<(Cpu, u64)>> {
        Ok(Some((Cpu::default(), 1)))
    }

    fn ticks(&self) -> u64 {
        100
    }

    fn uptime(&self) -> u64 {
        1000
    }

    fn total_memory(&mut self) -> u64 {
        1 << 30
    }
}
