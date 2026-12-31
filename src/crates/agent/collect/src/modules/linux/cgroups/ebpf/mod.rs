// SPDX-License-Identifier: GPL-3.0-or-later
//! What cgroups take from the eBPF plugin: it publishes numbers for each process in shared memory, and here those of the
//! processes of each cgroup are summed.
//!
//! [`Charts`] is called by the thread that charts cgroups: once a tick, and then for each of them.

mod charts;
mod layout;
mod procs;
mod segment;
mod sum;
mod sys;
#[cfg(test)]
mod tests;

use std::collections::HashMap;

pub(super) use self::charts::Charts;
use self::sum::{Cachestat, Dcstat, FD_SCALE, Fd, Socket};
use self::{
    segment::Segment,
    sum::{CachestatSum, DcstatSum, FdSum},
};
use crate::modules::linux::cgroups::Snapshot;

/// The values of one cgroup. None: the plugin does not publish this now.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Values {
    cachestat: Option<Cachestat>,
    dcstat: Option<Dcstat>,
    fd: Option<Fd>,
    socket: Option<Socket>,
}

/// One tick of a plugin that lives.
#[derive(Debug, Default)]
struct Round {
    /// The plugin counts failed calls on files too. None: it says nothing of files now.
    fd_errors: Option<bool>,
    /// Of each enabled cgroup, by [`Cgroup::instance`](crate::modules::linux::cgroups::Cgroup::instance).
    cgroups: HashMap<u64, Values>,
}

struct Reader {
    segment: Segment,
    cachestat: CachestatSum,
    dcstat: DcstatSum,
    fd: FdSum,
}

impl Default for Reader {
    /// Of the shared memory of the system.
    fn default() -> Self {
        Self::of(Segment::system())
    }
}

impl Reader {
    fn of(segment: Segment) -> Self {
        Self {
            segment,
            cachestat: CachestatSum::default(),
            dcstat: DcstatSum::default(),
            fd: FdSum::default(),
        }
    }

    /// `update_every` of the cgroups module. None while no plugin publishes.
    fn read(&mut self, snapshot: &Snapshot, update_every: u32) -> Option<Round> {
        let Self {
            segment,
            cachestat,
            dcstat,
            fd,
        } = self;
        let published = segment.refresh(segment::monotonic)?;
        let flags = published.header.flags;
        let has = |flag| flags & flag != 0;
        let (of_cachestat, of_dcstat) = (has(layout::CACHESTAT), has(layout::DCSTAT));
        let (of_fd, of_socket) = (has(layout::FD), has(layout::SOCKET));
        if !of_cachestat {
            cachestat.clear();
        }
        if !of_dcstat {
            dcstat.clear();
        }
        let errors = of_fd.then(|| has(layout::FD_ERRORS));
        if let Some(errors) = errors {
            fd.count_errors(errors);
            fd.start();
        }
        let mut round = Round {
            fd_errors: errors,
            cgroups: HashMap::new(),
        };
        if !(of_cachestat || of_dcstat || of_fd || of_socket) {
            return Some(round);
        }
        for cgroup in snapshot.cgroups.iter().filter(|c| c.is_enabled()) {
            let pids = procs::processes(&snapshot.hierarchy, &cgroup.id);
            let values = Values {
                cachestat: of_cachestat.then(|| cachestat.of(&pids, &published)),
                dcstat: of_dcstat.then(|| dcstat.of(&pids, &published)),
                fd: of_fd.then(|| fd.of(&pids, &published, update_every)),
                socket: of_socket.then(|| sum::socket(&pids, &published, update_every)),
            };
            round.cgroups.insert(cgroup.instance, values);
        }
        if of_cachestat {
            cachestat.prune(&published);
        }
        if of_dcstat {
            dcstat.prune(&published);
        }
        if of_fd {
            fd.prune(&published, update_every);
        }
        Some(round)
    }
}
