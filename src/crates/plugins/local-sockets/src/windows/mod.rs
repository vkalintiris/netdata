// SPDX-License-Identifier: GPL-3.0-or-later
//! How Windows tells its sockets: four tables, each row with the id of its process. There are no network namespaces, and
//! nothing is told of queues and round trip times.
//!
//! - `tables` reads them.
//! - `mib` says what a row means.
//!
//! The user of a socket is the number that `user-names` has for the id of the user of its process.

mod tables;

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::io;
use std::path::Path;
use std::sync::{Arc, Once};

use nd_sys::windows::{command_line, enable_debug_privilege, process_user, processes};

use crate::mib::{self, Row};
use crate::{Entry, Error, Identity, Process, ProcessDetails, Query, Report, command_line as line};

/// The process of a socket, as the entries tell it to the search for owners.
struct Owner {
    pid: u32,
    /// None when the process has ended.
    identity: Option<Identity>,
}

pub struct System {
    /// By the number of the socket.
    owners: RefCell<HashMap<u64, Arc<Owner>>>,
}

impl System {
    pub fn open(_host_prefix: &Path) -> Result<Self, Error> {
        static PRIVILEGE: Once = Once::new();
        // without it the processes of other users do not tell who runs them
        // a user without that right sees less, as in the task manager
        PRIVILEGE.call_once(|| {
            let _ = enable_debug_privilege();
        });
        Ok(Self {
            owners: RefCell::default(),
        })
    }

    pub fn own_namespace(&self) -> u64 {
        mib::NAMESPACE
    }

    pub fn entries(&self, query: &Query, report: &mut Report) -> Vec<Entry> {
        type Read = fn() -> io::Result<Vec<Row>>;
        let tables: [(bool, &str, Read); 4] = [
            (query.tcp4, "TCP of IPv4", tables::tcp4),
            (query.tcp6, "TCP of IPv6", tables::tcp6),
            (query.udp4, "UDP of IPv4", tables::udp4),
            (query.udp6, "UDP of IPv6", tables::udp6),
        ];
        let mut rows = Vec::new();
        report.time("tables", |report| {
            for (_, name, read) in tables.iter().filter(|table| table.0) {
                match read() {
                    Ok(found) => rows.extend(found),
                    Err(error) => {
                        report.warn(format!("cannot read the sockets of {name}: {error}"))
                    }
                }
            }
        });
        // after the tables: who started later than a socket was made is told by its start
        let all = report.time("process list", |report| {
            processes().unwrap_or_else(|error| {
                report.warn(format!("cannot list the processes: {error}"));
                Vec::new()
            })
        });
        report.processes = all.len();
        let all: HashMap<_, _> = all.into_iter().map(|one| (one.id, one)).collect();

        let mut users: HashMap<u32, Option<u32>> = HashMap::new();
        let mut owners = self.owners.borrow_mut();
        let numbered = (1u64..).zip(&rows);
        numbered
            .map(|(number, row)| {
                let process = all.get(&row.pid).filter(|one| row.may_be_of(one.started));
                let uid = process.and_then(|process| {
                    *users.entry(process.id).or_insert_with(|| {
                        process_user(process.id)
                            .ok()
                            .map(|sid| user_names::number_of(&sid))
                    })
                });
                if row.pid != 0 {
                    let identity = process.map(|process| Identity {
                        name: process.name.clone(),
                        parent: process.parent,
                        start_time: process.started,
                    });
                    let owner = Owner {
                        pid: row.pid,
                        identity,
                    };
                    owners.insert(number, Arc::new(owner));
                }
                row.entry(number, uid)
            })
            .collect()
    }

    pub fn owners(
        &self,
        inodes: HashSet<u64>,
        details: ProcessDetails,
        _report: &mut Report,
    ) -> HashMap<u64, Arc<Process>> {
        let owners = self.owners.borrow();
        // one for each process, and one for what has ended under the same id
        let mut described: HashMap<(u32, bool), Arc<Process>> = HashMap::new();
        inodes
            .into_iter()
            .filter_map(|inode| Some((inode, owners.get(&inode)?)))
            .map(|(inode, owner)| {
                let key = (owner.pid, owner.identity.is_some());
                let process = described
                    .entry(key)
                    .or_insert_with(|| Arc::new(describe(owner, details)));
                (inode, process.clone())
            })
            .collect()
    }
}

fn describe(owner: &Owner, details: ProcessDetails) -> Process {
    let command = || {
        let command = command_line(owner.pid).unwrap_or_default();
        let bytes = command.as_bytes();
        line::in_one_line(bytes.get(..line::MAX).unwrap_or(bytes))
    };
    let wants_command = details.command_line && owner.identity.is_some();
    Process {
        pid: owner.pid,
        identity: owner.identity.clone().filter(|_| details.identity),
        command_line: wants_command.then(command).unwrap_or_default(),
    }
}
