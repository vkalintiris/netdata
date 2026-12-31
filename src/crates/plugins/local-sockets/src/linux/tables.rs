// SPDX-License-Identifier: GPL-3.0-or-later
//! The kernel's tables of sockets: which to read, and in which way.

use std::io;

use super::proc_fs::ProcFs;
use super::{proc_net, sock_diag};
use crate::{Entry, Protocol, Query};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Table {
    pub protocol: Protocol,
    pub v6: bool,
}

impl Table {
    /// The file in `/proc/net`.
    fn file_name(self) -> &'static str {
        match (self.protocol, self.v6) {
            (Protocol::Tcp, false) => "tcp",
            (Protocol::Tcp, true) => "tcp6",
            (Protocol::Udp, false) => "udp",
            (Protocol::Udp, true) => "udp6",
        }
    }
}

/// What to read in every namespace.
pub struct Request {
    tables: Vec<Table>,
    pub only_listeners: bool,
    pub tcp_info: bool,
    netlink: bool,
}

impl Request {
    pub fn new(query: &Query) -> Self {
        let wanted = [
            (query.tcp4, Protocol::Tcp, false),
            (query.udp4, Protocol::Udp, false),
            (query.tcp6, Protocol::Tcp, true),
            (query.udp6, Protocol::Udp, true),
        ];
        Self {
            tables: wanted
                .into_iter()
                .filter(|(wanted, ..)| *wanted)
                .map(|(_, protocol, v6)| Table { protocol, v6 })
                .collect(),
            only_listeners: query.directions.only_listeners(),
            tcp_info: query.tcp_info,
            netlink: query.netlink,
        }
    }

    /// Reads the namespace that the calling thread is in. `process` is one in the same namespace, a PID or `self`.
    pub fn read(
        &self,
        proc: &ProcFs,
        process: &str,
        namespace: u64,
        warn: &mut impl FnMut(String),
    ) -> Vec<Entry> {
        self.read_with(proc, process, namespace, self.netlink, warn)
    }

    /// Reads the namespace of `process`, wherever the calling thread is.
    pub fn read_files(
        &self,
        proc: &ProcFs,
        process: &str,
        namespace: u64,
        warn: &mut impl FnMut(String),
    ) -> Vec<Entry> {
        self.read_with(proc, process, namespace, false, warn)
    }

    fn read_with(
        &self,
        proc: &ProcFs,
        process: &str,
        namespace: u64,
        netlink: bool,
        warn: &mut impl FnMut(String),
    ) -> Vec<Entry> {
        let mut entries = Vec::new();
        for table in &self.tables {
            if netlink {
                match sock_diag::read(*table, self, namespace) {
                    Ok(found) => {
                        entries.extend(found);
                        continue;
                    }
                    // the same for every table and namespace, so that the report says it once
                    Err(error) => warn(format!("reading /proc/net instead of netlink: {error}")),
                }
            }
            let path = format!("{process}/net/{}", table.file_name());
            match proc.read(&path) {
                Ok(text) => {
                    let (mut found, damaged) = proc_net::parse(&text, table.protocol, namespace);
                    if damaged > 0 {
                        warn(format!("cannot understand {damaged} lines of {path}"));
                    }
                    if self.only_listeners {
                        found.retain(Entry::is_listener);
                    }
                    entries.extend(found);
                }
                // a kernel without IPv6
                Err(error) if table.v6 && error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => warn(format!("cannot read {path}: {error}")),
            }
        }
        entries
    }
}
