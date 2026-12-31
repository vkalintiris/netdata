// SPDX-License-Identifier: GPL-3.0-or-later
//! How Linux tells its sockets.
//!
//! - `sock_diag` asks over netlink. It is quick, and knows more than the files.
//! - `proc_net` reads `/proc/net/tcp` and the like, where netlink is missing or forbidden.
//! - `namespaces` does the same in the network namespaces of containers.
//! - `processes` finds who holds the sockets.
//! - `proc_fs` opens and reads what is in `/proc`.

mod namespaces;
mod proc_fs;
mod proc_net;
mod processes;
mod sock_diag;
mod tables;

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::Arc;

use crate::{Entry, Error, Process, ProcessDetails, Query, Report};
use proc_fs::ProcFs;
use tables::Request;

pub struct System {
    proc: ProcFs,
    own_namespace: u64,
}

impl System {
    pub fn open(host_prefix: &Path) -> Result<Self, Error> {
        Ok(Self {
            proc: ProcFs::open(host_prefix)?,
            own_namespace: namespaces::own().map_err(Error::OwnNamespace)?,
        })
    }

    pub fn own_namespace(&self) -> u64 {
        self.own_namespace
    }

    pub fn entries(&self, query: &Query, report: &mut Report) -> Vec<Entry> {
        let request = Request::new(query);
        let mut entries = report.time("own namespace", |report| {
            request.read(&self.proc, "self", self.own_namespace, &mut |warning| {
                report.warn(warning)
            })
        });
        if query.namespaces {
            entries.extend(report.time("other namespaces", |report| {
                namespaces::read_others(&self.proc, &request, self.own_namespace, report)
            }));
        }
        entries
    }

    pub fn owners(
        &self,
        inodes: HashSet<u64>,
        details: ProcessDetails,
        report: &mut Report,
    ) -> HashMap<u64, Arc<Process>> {
        processes::owners(&self.proc, inodes, details, report)
    }
}
