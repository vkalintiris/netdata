// SPDX-License-Identifier: GPL-3.0-or-later
//! For the systems that tell sockets only by process, FreeBSD and macOS: the sockets that were found, each once with the
//! process that counts for it. The owners are then at hand.

use std::collections::{HashMap, HashSet, hash_map::Entry as Slot};
use std::sync::Arc;

use crate::{
    Entry, Identity, Process, ProcessDetails, Protocol, Query, Report, State, command_line,
};

/// A process that holds sockets, as its system tells of it.
pub struct Holder {
    pub pid: i32,
    pub parent: u32,
    pub uid: u32,
    pub name: String,
    /// Microseconds since the epoch.
    pub started: u64,
}

/// What processes are sorted by before their sockets are added: the first to be added counts, and PID 1 counts last.
pub fn rank(pid: i32) -> (bool, i32) {
    (pid == 1, pid)
}

/// The sockets of a system, each once; `S` is what the system tells of one.
pub struct ByProcess<S> {
    held: HashMap<u64, (S, Arc<Holder>)>,
    /// Processes that were looked at, and those of them that did not let us.
    pub processes: usize,
    pub denied: usize,
}

impl<S> ByProcess<S> {
    pub fn new(processes: usize) -> Self {
        Self {
            held: HashMap::new(),
            processes,
            denied: 0,
        }
    }

    /// `id` tells one socket from another.
    pub fn add(&mut self, holder: Holder, sockets: Vec<S>, id: impl Fn(&S) -> u64) {
        let holder = Arc::new(holder);
        for socket in sockets {
            if let Slot::Vacant(slot) = self.held.entry(id(&socket)) {
                slot.insert((socket, holder.clone()));
            }
        }
    }

    /// What `entry` makes of each socket and the user of its process, as far as the query asks for it.
    pub fn entries(
        &self,
        query: &Query,
        report: &mut Report,
        entry: impl Fn(&S, u32) -> Option<Entry>,
    ) -> Vec<Entry> {
        report.processes = self.processes;
        report.processes_denied = self.denied;
        if self.denied > 0 {
            report.warn(format!(
                "without the privileges to look at {} of {} processes, their sockets are missing",
                self.denied, self.processes
            ));
        }
        let held = self.held.values();
        held.filter_map(|(socket, holder)| entry(socket, holder.uid))
            .filter(|entry| match (entry.protocol, entry.local.is_ipv4()) {
                (Protocol::Tcp, true) => query.tcp4,
                (Protocol::Tcp, false) => query.tcp6,
                (Protocol::Udp, true) => query.udp4,
                (Protocol::Udp, false) => query.udp6,
            })
            .collect()
    }

    /// `arguments` gives those of a process, each with a zero at its end.
    pub fn owners(
        &self,
        inodes: HashSet<u64>,
        details: ProcessDetails,
        arguments: impl Fn(i32) -> Vec<u8>,
    ) -> HashMap<u64, Arc<Process>> {
        let mut described: HashMap<i32, Arc<Process>> = HashMap::new();
        let held = inodes
            .iter()
            .filter_map(|inode| self.held.get_key_value(inode));
        held.map(|(inode, (_, holder))| {
            let process = described
                .entry(holder.pid)
                .or_insert_with(|| Arc::new(describe(holder, details, &arguments)));
            (*inode, process.clone())
        })
        .collect()
    }
}

fn describe(
    holder: &Holder,
    details: ProcessDetails,
    arguments: impl Fn(i32) -> Vec<u8>,
) -> Process {
    let identity = || Identity {
        name: holder.name.clone(),
        parent: holder.parent,
        start_time: holder.started,
    };
    let command_line = || {
        let mut arguments = arguments(holder.pid);
        arguments.truncate(command_line::MAX);
        command_line::in_one_line(&arguments)
    };
    Process {
        pid: holder.pid.unsigned_abs(),
        identity: details.identity.then(identity),
        command_line: details.command_line.then(command_line).unwrap_or_default(),
    }
}

/// From `TCPS_*` of `netinet/tcp_fsm.h`, which the two systems share.
pub fn state(number: u32) -> Option<State> {
    Some(match number {
        0 => State::Close,
        1 => State::Listen,
        2 => State::SynSent,
        3 => State::SynReceived,
        4 => State::Established,
        5 => State::CloseWait,
        6 => State::FinWait1,
        7 => State::Closing,
        8 => State::LastAck,
        9 => State::FinWait2,
        10 => State::TimeWait,
        _ => return None,
    })
}
