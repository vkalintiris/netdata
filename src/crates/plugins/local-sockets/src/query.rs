// SPDX-License-Identifier: GPL-3.0-or-later
//! What a caller asks for, and what it gets.

use std::collections::HashSet;
use std::path::PathBuf;

use crate::{Direction, Entry, Report, Socket, direction, system};

/// Each part that is not asked for saves work. Start from [`Query::listeners`] or [`Query::everything`].
#[derive(Clone, Debug)]
pub struct Query {
    /// Where the root directory of the host is, if this runs in a container; otherwise empty.
    pub host_prefix: PathBuf,
    pub tcp4: bool,
    pub tcp6: bool,
    pub udp4: bool,
    pub udp6: bool,
    /// If only listeners are wanted, the kernel does not walk through its connections.
    pub directions: Directions,
    /// Also read the other network namespaces, those of containers.
    pub namespaces: bool,
    /// Fill [`crate::Entry::tcp_info`].
    pub tcp_info: bool,
    /// What to find out about the processes that hold the sockets. If nothing, they are not looked for.
    pub processes: ProcessDetails,
    /// Ask the kernel over netlink, and read `/proc/net` only if that fails. Otherwise always read `/proc/net`.
    pub netlink: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Directions {
    pub listen: bool,
    pub inbound: bool,
    pub outbound: bool,
    /// Both sides on this host.
    pub local: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ProcessDetails {
    /// Fill [`crate::Process::identity`].
    pub identity: bool,
    /// Fill [`crate::Process::command_line`].
    pub command_line: bool,
}

/// The sockets at the time of a scan.
#[derive(Debug)]
pub struct Snapshot {
    /// In no particular order.
    pub sockets: Vec<Socket>,
    /// The network namespace of this process. Sockets of others belong to containers.
    pub own_namespace: u64,
    pub report: Report,
}

/// Why nothing could be read. Lesser trouble is in [`Report::warnings`].
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("cannot open {}: {source}", path.display())]
    Proc {
        path: PathBuf,
        source: std::io::Error,
    },
    #[error("{} is not the file system of processes", path.display())]
    NotProc { path: PathBuf },
    #[error("cannot tell the own network namespace: {0}")]
    OwnNamespace(std::io::Error),
    #[error("cannot list the processes: {0}")]
    Processes(std::io::Error),
}

impl Query {
    /// All that listens, with the command lines of the processes.
    pub fn listeners() -> Self {
        Self {
            host_prefix: PathBuf::new(),
            tcp4: true,
            tcp6: true,
            udp4: true,
            udp6: true,
            directions: Directions {
                listen: true,
                ..Directions::default()
            },
            namespaces: true,
            tcp_info: false,
            processes: ProcessDetails {
                identity: false,
                command_line: true,
            },
            netlink: true,
        }
    }

    /// All sockets with all that can be known.
    pub fn everything() -> Self {
        Self {
            directions: Directions {
                listen: true,
                inbound: true,
                outbound: true,
                local: true,
            },
            tcp_info: true,
            processes: ProcessDetails {
                identity: true,
                command_line: true,
            },
            ..Self::listeners()
        }
    }

    pub fn run(&self) -> Result<Snapshot, Error> {
        let mut report = Report::default();
        let system = system::System::open(&self.host_prefix)?;

        let mut entries = system.entries(self, &mut report);
        drop_repeats(&mut entries);

        let mut sockets: Vec<_> = report.time("directions", |_| {
            direction::classify(entries)
                .filter(|(_, direction)| self.directions.contains(*direction))
                .map(|(entry, direction)| Socket {
                    entry,
                    direction,
                    process: None,
                })
                .collect()
        });

        if self.processes != ProcessDetails::default() {
            let inodes = sockets.iter().map(|socket| socket.entry.inode).collect();
            let owners = report.time("processes", |report| {
                system.owners(inodes, self.processes, report)
            });
            for socket in &mut sockets {
                socket.process = owners.get(&socket.entry.inode).cloned();
            }
        }

        Ok(Snapshot {
            sockets,
            own_namespace: system.own_namespace(),
            report,
        })
    }
}

/// The kernel may repeat a socket if its table changes while it is read. The inode alone does not
/// tell a repetition: the subflows of an MPTCP connection share it and differ in their addresses.
fn drop_repeats(entries: &mut Vec<Entry>) {
    let mut seen = HashSet::with_capacity(entries.len());
    entries.retain(|entry| seen.insert((entry.inode, entry.local, entry.remote)));
}

impl Directions {
    #[cfg(target_os = "linux")]
    pub(crate) fn only_listeners(self) -> bool {
        !(self.inbound || self.outbound || self.local)
    }

    fn contains(self, direction: Direction) -> bool {
        match direction {
            Direction::Listen => self.listen,
            Direction::Inbound => self.inbound,
            Direction::Outbound => self.outbound,
            Direction::LocalInbound | Direction::LocalOutbound => self.local,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Protocol, Queues, State};

    fn entry(inode: u64, local: &str, remote: &str, state: State) -> Entry {
        Entry {
            protocol: Protocol::Tcp,
            state,
            local: local.parse().unwrap(),
            remote: remote.parse().unwrap(),
            inode,
            namespace: 1,
            uid: None,
            v6_only: None,
            queues: Queues::Data {
                receive: 0,
                send: 0,
            },
            tcp_info: None,
        }
    }

    #[test]
    fn a_repeated_socket_is_dropped_and_each_subflow_stays() {
        let first = entry(5, "127.0.0.1:80", "127.0.0.1:4000", State::Established);
        let second = entry(5, "127.0.0.1:80", "127.0.0.2:5000", State::Established);
        let again = entry(5, "127.0.0.1:80", "127.0.0.1:4000", State::CloseWait);

        let mut entries = vec![first.clone(), second.clone(), again];
        drop_repeats(&mut entries);
        assert_eq!(entries, [first, second]);
    }
}
