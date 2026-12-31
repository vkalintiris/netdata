// SPDX-License-Identifier: GPL-3.0-or-later
//! A system made up by tests.

use std::{
    collections::BTreeMap,
    io,
    sync::{Arc, Mutex},
};

use super::{Stat, State, Status, System};
use crate::{
    counters::{Cpu, Io, Work},
    files::Walk,
};

#[derive(Clone, Default)]
pub struct FakeProcess {
    pub command: String,
    pub command_line: String,
    /// Who asks for the arguments waits for ever.
    pub silent: bool,
    pub cgroup: String,
    pub parent: u32,
    pub kernel: bool,
    pub started: u64,
    pub state: State,
    pub own: Work,
    pub children: Work,
    pub status: Status,
    pub io: Option<Io>,
    pub files: Vec<String>,
    pub limit: Option<u64>,
    pub proportional: Option<u64>,
}

#[derive(Default)]
pub struct Fake {
    pub processes: BTreeMap<u32, FakeProcess>,
    /// Which processes were asked for their proportional memory.
    pub asked: Vec<u32>,
    /// The same for their ids in namespaces.
    pub asked_ids: Vec<u32>,
    /// The processes at the start of the scan, for the thread that reads arguments.
    seen: Arc<Mutex<BTreeMap<u32, FakeProcess>>>,
}

impl Fake {
    /// Adds a process whose arguments are only its name.
    pub fn start(&mut self, id: u32, parent: u32, command: &str) -> &mut FakeProcess {
        let process = FakeProcess {
            command: command.chars().take(15).collect(),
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
    fn begin_scan(&mut self) -> io::Result<()> {
        *self.seen.lock().unwrap() = self.processes.clone();
        Ok(())
    }

    fn processes(&mut self, ids: &mut Vec<u32>) -> io::Result<()> {
        ids.extend(self.processes.keys());
        Ok(())
    }

    fn stat(&mut self, id: u32) -> io::Result<Stat<'_>> {
        let process = self.get(id)?;
        Ok(Stat {
            command: process.command.as_bytes(),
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

    fn io(&mut self, id: u32) -> io::Result<Io> {
        self.get(id)?
            .io
            .ok_or(io::ErrorKind::PermissionDenied.into())
    }

    fn arguments_reader(&self) -> impl Fn(&u32) -> io::Result<Box<[u8]>> + Send + Sync + 'static {
        let seen = self.seen.clone();
        move |id| {
            let process = seen.lock().unwrap().get(id).cloned();
            let process = process.ok_or(io::ErrorKind::NotFound)?;
            if process.silent {
                loop {
                    std::thread::park();
                }
            }
            Ok(process.command_line.into_bytes().into())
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

    fn proportional_memory(&mut self, id: u32) -> io::Result<u64> {
        self.asked.push(id);
        self.get(id)?
            .proportional
            .ok_or(io::ErrorKind::PermissionDenied.into())
    }

    fn cpu(&mut self) -> io::Result<Cpu> {
        Ok(Cpu::default())
    }

    fn processors(&self) -> u64 {
        1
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
