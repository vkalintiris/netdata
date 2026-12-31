// SPDX-License-Identifier: GPL-3.0-or-later
//! How FreeBSD tells its sockets.
//!
//! The files of each process have the addresses of its sockets, also in jails with a network of their own. The lists of
//! control blocks add the state and more, but only for the network that this process is in. `/proc` is not needed.

use std::collections::{HashMap, HashSet, hash_map::Entry as Slot};
use std::io;
use std::path::Path;
use std::sync::Arc;

use nd_sys::freebsd::processes;
use nd_sys::freebsd::sockets::{self, ControlBlock, OpenSocket, Transport};

use crate::{
    Entry, Error, Identity, Process, ProcessDetails, Protocol, Query, Queues, Report, State,
    TcpInfo, command_line,
};

/// Containers are jails here, which share the network of the host or have one that has no number.
const NAMESPACE: u64 = 0;

pub struct System {
    /// Each socket once, by its control block.
    held: HashMap<u64, Held>,
    processes: usize,
    denied: usize,
}

struct Held {
    socket: OpenSocket,
    process: Arc<processes::Process>,
}

impl System {
    /// Looks at the files of all processes.
    pub fn open(_host_prefix: &Path) -> Result<Self, Error> {
        let mut all = processes::all().map_err(Error::Processes)?;
        // the first one to be found counts, and PID 1 should count last
        all.sort_unstable_by_key(|process| (process.pid == 1, process.pid));
        let mut system = Self {
            held: HashMap::new(),
            processes: all.len(),
            denied: 0,
        };
        for process in all {
            match sockets::of_process(process.pid) {
                Ok(sockets) => system.add(process, sockets),
                Err(error) if error.kind() == io::ErrorKind::PermissionDenied => system.denied += 1,
                // it has ended
                Err(_) => {}
            }
        }
        Ok(system)
    }

    fn add(&mut self, process: processes::Process, sockets: Vec<OpenSocket>) {
        let process = Arc::new(process);
        for socket in sockets {
            if let Slot::Vacant(slot) = self.held.entry(socket.block) {
                let process = process.clone();
                slot.insert(Held { socket, process });
            }
        }
    }

    pub fn own_namespace(&self) -> u64 {
        NAMESPACE
    }

    pub fn entries(&self, query: &Query, report: &mut Report) -> Vec<Entry> {
        report.processes = self.processes;
        report.processes_denied = self.denied;
        if self.denied > 0 {
            report.warn(format!(
                "without the privileges to look at {} of {} processes, their sockets are missing",
                self.denied, self.processes
            ));
        }
        let mut blocks = HashMap::new();
        for transport in [Transport::Tcp, Transport::Udp] {
            match sockets::control_blocks(transport) {
                Ok(found) => blocks.extend(found.into_iter().map(|block| (block.block, block))),
                Err(error) => report.warn(format!("cannot read the states of sockets: {error}")),
            }
        }
        let held = self.held.values();
        held.filter_map(|held| {
            entry(
                &held.socket,
                held.process.uid,
                blocks.get(&held.socket.block),
            )
        })
        .filter(|entry| match (entry.protocol, entry.local.is_ipv4()) {
            (Protocol::Tcp, true) => query.tcp4,
            (Protocol::Tcp, false) => query.tcp6,
            (Protocol::Udp, true) => query.udp4,
            (Protocol::Udp, false) => query.udp6,
        })
        .collect()
    }

    pub fn owners(
        &self,
        inodes: HashSet<u64>,
        details: ProcessDetails,
        _report: &mut Report,
    ) -> HashMap<u64, Arc<Process>> {
        let mut described: HashMap<i32, Arc<Process>> = HashMap::new();
        let held = inodes
            .iter()
            .filter_map(|inode| self.held.get_key_value(inode));
        held.map(|(inode, held)| {
            let process = described
                .entry(held.process.pid)
                .or_insert_with(|| Arc::new(describe(&held.process, details)));
            (*inode, process.clone())
        })
        .collect()
    }
}

/// `None` for a socket that is not in use: it has no port yet, or its connection is over.
fn entry(socket: &OpenSocket, uid: u32, block: Option<&ControlBlock>) -> Option<Entry> {
    let (local, remote) = (socket.local, socket.remote);
    let nowhere = match local.is_ipv4() {
        true => ([0; 4], 0).into(),
        false => ([0; 16], 0).into(),
    };
    let remote = remote.unwrap_or(nowhere);
    let has_other_side = remote.port() != 0;
    let tcp = block.and_then(|block| block.tcp);
    let (protocol, state) = match socket.transport {
        Transport::Udp if has_other_side => (Protocol::Udp, State::Established),
        Transport::Udp => (Protocol::Udp, State::Close),
        Transport::Tcp => {
            let state = match tcp {
                Some(tcp) => state(tcp.state)?,
                None if has_other_side => State::Established,
                None => State::Listen,
            };
            (Protocol::Tcp, state)
        }
    };
    if local.port() == 0 || (protocol, state) == (Protocol::Tcp, State::Close) {
        return None;
    }
    Some(Entry {
        protocol,
        state,
        local,
        remote,
        inode: socket.block,
        namespace: NAMESPACE,
        uid: Some(uid),
        v6_only: block
            .filter(|_| local.is_ipv6() && !has_other_side)
            .map(|block| !block.ipv4),
        queues: match block {
            Some(block) if state == State::Listen => Queues::Listener {
                waiting: block.waiting,
                backlog: Some(block.backlog),
            },
            _ => Queues::Data {
                receive: socket.received,
                send: socket.to_send,
            },
        },
        // the round trip time is told only to the process that has the socket
        tcp_info: tcp.filter(|_| state != State::Listen).map(|tcp| TcpInfo {
            retransmissions: Some(tcp.retransmitted),
            ..TcpInfo::default()
        }),
    })
}

/// From `TCPS_*` of `netinet/tcp_fsm.h`.
fn state(number: u32) -> Option<State> {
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

fn describe(process: &processes::Process, details: ProcessDetails) -> Process {
    let identity = || Identity {
        name: process.name.clone(),
        parent: process.parent.unsigned_abs(),
        start_time: process.started,
    };
    let command_line = || {
        let mut arguments = processes::arguments(process.pid).unwrap_or_default();
        arguments.truncate(command_line::MAX);
        command_line::in_one_line(&arguments)
    };
    Process {
        pid: process.pid.unsigned_abs(),
        identity: details.identity.then(identity),
        command_line: details.command_line.then(command_line).unwrap_or_default(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn socket(transport: Transport, local: &str, remote: Option<&str>) -> OpenSocket {
        OpenSocket {
            block: 7,
            transport,
            local: local.parse().unwrap(),
            remote: remote.map(|remote| remote.parse().unwrap()),
            received: 3,
            to_send: 4,
        }
    }

    fn block(state: u32) -> ControlBlock {
        ControlBlock {
            block: 7,
            ipv4: true,
            ipv6: true,
            waiting: 1,
            backlog: 128,
            tcp: Some(sockets::Tcp {
                state,
                retransmitted: 2,
            }),
        }
    }

    #[test]
    fn a_listener_has_connections_that_wait() {
        let listener = socket(Transport::Tcp, "[::]:80", None);
        let entry = entry(&listener, 5, Some(&block(1))).unwrap();
        assert_eq!((entry.state, entry.uid), (State::Listen, Some(5)));
        assert_eq!(entry.remote, "[::]:0".parse().unwrap());
        assert_eq!(entry.v6_only, Some(false));
        let backlog = Some(128);
        assert_eq!(
            entry.queues,
            Queues::Listener {
                waiting: 1,
                backlog
            }
        );
        assert_eq!(entry.tcp_info, None);
    }

    #[test]
    fn without_a_control_block_the_other_side_tells_the_state() {
        let state = |remote| {
            let jailed = socket(Transport::Tcp, "10.0.0.2:80", remote);
            let entry = entry(&jailed, 0, None).unwrap();
            (entry.state, entry.queues, entry.tcp_info)
        };
        let queues = Queues::Data {
            receive: 3,
            send: 4,
        };
        let connected = Some("10.0.0.1:4000");
        assert_eq!(state(connected), (State::Established, queues, None));
        assert_eq!(state(None), (State::Listen, queues, None));
    }

    #[test]
    fn sockets_that_are_not_in_use_are_left_out() {
        let bound = socket(Transport::Tcp, "127.0.0.1:80", None);
        assert_eq!(entry(&bound, 0, Some(&block(0))), None);
        let new = socket(Transport::Udp, "0.0.0.0:0", None);
        assert_eq!(entry(&new, 0, None), None);
    }
}
