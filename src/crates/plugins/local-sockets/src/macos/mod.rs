// SPDX-License-Identifier: GPL-3.0-or-later
//! How macOS tells its sockets.
//!
//! Only the descriptors of processes tell them: to root those of all processes, to others those of their own. A socket
//! that no process has, such as one in `TIME_WAIT`, is not seen. The kernel does not tell round trip times or
//! retransmissions here, and there are no containers with a network of their own.

use std::collections::{HashMap, HashSet};
use std::io;
use std::os::unix::ffi::OsStringExt;
use std::path::Path;
use std::sync::Arc;

use nd_sys::macos::processes;
use nd_sys::macos::sockets::{self, OpenSocket, Transport};

use crate::by_process::{ByProcess, Holder, rank, state};
use crate::{Entry, Error, Process, ProcessDetails, Protocol, Query, Queues, Report, State};

/// There are no network namespaces here: all sockets are in this one.
const NAMESPACE: u64 = 0;

/// The longest name of a process that is shown, in bytes: what `ps` and other tools of the system show of many.
const NAME_MAX: usize = 15;

pub struct System {
    held: ByProcess<OpenSocket>,
    /// Sockets that the kernel described in a form that is not known.
    unknown: usize,
}

impl System {
    /// Looks at the descriptors of all processes.
    pub fn open(_host_prefix: &Path) -> Result<Self, Error> {
        let mut all = processes::all().map_err(Error::Processes)?;
        // the kernel is no process here
        all.retain(|process| process.pid > 0);
        all.sort_unstable_by_key(|process| rank(process.pid));
        let mut system = Self {
            held: ByProcess::new(all.len()),
            unknown: 0,
        };
        for process in all {
            match sockets::of_process(process.pid) {
                Ok(found) => {
                    system.unknown += found.unknown;
                    if !found.open.is_empty() {
                        let name = process.long_name();
                        let holder = Holder {
                            pid: process.pid,
                            parent: process.parent.cast_unsigned(),
                            uid: process.uid,
                            name: short(String::from_utf8_lossy(&name).into_owned()),
                            started: process.started,
                        };
                        system.held.add(holder, found.open, |socket| socket.id);
                    }
                }
                Err(error) if error.kind() == io::ErrorKind::PermissionDenied => {
                    system.held.denied += 1;
                }
                // it has ended
                Err(_) => {}
            }
        }
        Ok(system)
    }

    pub fn own_namespace(&self) -> u64 {
        NAMESPACE
    }

    pub fn entries(&self, query: &Query, report: &mut Report) -> Vec<Entry> {
        if self.unknown > 0 {
            report.warn(format!(
                "{} sockets are missing: this kernel describes them in a form that is not known",
                self.unknown
            ));
        }
        self.held.entries(query, report, entry)
    }

    pub fn owners(
        &self,
        inodes: HashSet<u64>,
        details: ProcessDetails,
        _report: &mut Report,
    ) -> HashMap<u64, Arc<Process>> {
        self.held.owners(inodes, details, arguments)
    }
}

/// Those of the process, or else, when it is not sure which they are, the path of its program, which the kernel tells to
/// everybody.
fn arguments(pid: i32) -> Vec<u8> {
    let given = processes::arguments(pid).ok();
    let given = given.filter(|arguments| !arguments.is_empty());
    let program = || processes::path(pid).ok();
    given
        .or_else(|| program().map(|path| path.into_os_string().into_vec()))
        .unwrap_or_default()
}

fn short(mut name: String) -> String {
    let mut end = NAME_MAX.min(name.len());
    while !name.is_char_boundary(end) {
        end -= 1;
    }
    name.truncate(end);
    name
}

/// `None` for a socket that is not in use: it has no port yet, or its connection is over.
fn entry(socket: &OpenSocket, uid: u32) -> Option<Entry> {
    let local = socket.local;
    let nowhere = match local.is_ipv4() {
        true => ([0; 4], 0).into(),
        false => ([0; 16], 0).into(),
    };
    let remote = socket.remote.unwrap_or(nowhere);
    let (protocol, state) = match socket.transport {
        Transport::Udp if socket.remote.is_some() => (Protocol::Udp, State::Established),
        Transport::Udp => (Protocol::Udp, State::Close),
        Transport::Tcp => (Protocol::Tcp, state(socket.state)?),
    };
    if local.port() == 0 || (protocol, state) == (Protocol::Tcp, State::Close) {
        return None;
    }
    Some(Entry {
        protocol,
        state,
        local,
        remote,
        inode: socket.id,
        namespace: NAMESPACE,
        uid: Some(uid),
        v6_only: socket.v6_only,
        queues: match state {
            State::Listen => Queues::Listener {
                waiting: socket.waiting,
                backlog: Some(socket.backlog),
            },
            _ => Queues::Data {
                receive: socket.received,
                send: socket.to_send,
            },
        },
        tcp_info: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn socket(transport: Transport, local: &str, remote: Option<&str>, state: u32) -> OpenSocket {
        OpenSocket {
            id: 7,
            transport,
            local: local.parse().unwrap(),
            remote: remote.map(|remote| remote.parse().unwrap()),
            v6_only: None,
            state,
            received: 3,
            to_send: 4,
            waiting: 1,
            backlog: 128,
        }
    }

    #[test]
    fn a_listener_has_connections_that_wait_and_others_have_bytes() {
        let listener = entry(&socket(Transport::Tcp, "[::]:80", None, 1), 5).unwrap();
        assert_eq!((listener.state, listener.uid), (State::Listen, Some(5)));
        assert_eq!(listener.remote, "[::]:0".parse().unwrap());
        let backlog = Some(128);
        assert_eq!(
            listener.queues,
            Queues::Listener {
                waiting: 1,
                backlog
            }
        );

        let connected = socket(Transport::Tcp, "192.0.2.1:80", Some("192.0.2.2:90"), 4);
        let connected = entry(&connected, 0).unwrap();
        assert_eq!(connected.state, State::Established);
        let queues = Queues::Data {
            receive: 3,
            send: 4,
        };
        assert_eq!(connected.queues, queues);
    }

    #[test]
    fn sockets_that_are_not_in_use_are_left_out() {
        let bound = socket(Transport::Tcp, "127.0.0.1:80", None, 0);
        assert_eq!(entry(&bound, 0), None);
        let new = socket(Transport::Udp, "0.0.0.0:0", None, 0);
        assert_eq!(entry(&new, 0), None);
        let unknown = socket(Transport::Tcp, "127.0.0.1:80", None, 11);
        assert_eq!(entry(&unknown, 0), None);
    }

    #[test]
    fn a_name_is_short_and_whole() {
        assert_eq!(
            short("a-very-long-name-of-a-program".into()),
            "a-very-long-nam"
        );
        assert_eq!(short("abcdefghijklmnü".into()), "abcdefghijklmn");
        assert_eq!(short("short".into()), "short");
    }
}
