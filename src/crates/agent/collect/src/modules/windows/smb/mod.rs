// SPDX-License-Identifier: GPL-3.0-or-later
//! The shares that this machine offers over SMB. Their counters come through PDH: the registry gives some of them under the
//! wrong names on some builds of Windows.

use std::{collections::BTreeMap, io, time::Duration};

use super::Env;
#[cfg(windows)]
use super::ModuleDef;
use crate::{ChartDef, Charts, Cx, Devices, Failure, Instance, Module, Table, Value, dim};

#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub(super) const MODULE: ModuleDef = windows::MODULE;

/// The counters of `SMB Server Shares`, in the order of [`Values`].
const COUNTERS: [&str; 8] = [
    "Current Open File Count",
    "Write Requests/sec",
    "Read Requests/sec",
    "Metadata Requests/sec",
    "Files Opened/sec",
    "Tree Connect Count",
    "Received Bytes/sec",
    "Sent Bytes/sec",
];

/// Seconds between two tries to open a query, and that a query with a counter that gives nothing stays.
const AGAIN: Duration = Duration::from_secs(60);
/// A query that failed so often in a row is opened anew: the provider of the counters may have been replaced.
const FAILURES: u32 = 60;

/// The values of each share, in the order of [`COUNTERS`]; None for one that has no value now.
type Rows = BTreeMap<String, Vec<Option<u64>>>;

/// An open query.
trait Query {
    fn read(&mut self) -> io::Result<Rows>;
}

type Open = Box<dyn FnMut() -> io::Result<Box<dyn Query>>>;

/// The values of one share.
struct Values([Option<u64>; 8]);

impl Values {
    fn of(row: &[Option<u64>]) -> Self {
        Self(std::array::from_fn(|at| row.get(at).copied().flatten()))
    }
}

impl Values {
    fn get(&self, at: usize) -> Value {
        Value::or_absent(self.0.get(at).copied().flatten())
    }
}

const CHART: ChartDef<Values> = ChartDef {
    type_id: "smb",
    family: "shares",
    ..ChartDef::LINE
};

static CHARTS: [ChartDef<Values>; 7] = [
    ChartDef {
        id: "smb_share_{}_current_open_file_count",
        context: "smb.server_shares_current_open_file_count",
        title: "Current open file count on the SMB share",
        units: "files",
        priority: 21316,
        dims: &[dim("open").absolute(|s: &Values| s.get(0))],
        ..CHART
    },
    ChartDef {
        id: "smb_share_{}_write_requests",
        context: "smb.server_shares_write_requests",
        title: "Write requests on the SMB share",
        units: "requests/s",
        priority: 21317,
        dims: &[dim("writes").incremental(|s: &Values| s.get(1))],
        ..CHART
    },
    ChartDef {
        id: "smb_share_{}_read_requests",
        context: "smb.server_shares_read_requests",
        title: "Read requests on the SMB share",
        units: "requests/s",
        priority: 21318,
        dims: &[dim("reads").incremental(|s: &Values| s.get(2))],
        ..CHART
    },
    ChartDef {
        id: "smb_share_{}_metadata_requests",
        context: "smb.server_shares_metadata_requests",
        title: "Metadata requests on the SMB share",
        units: "requests/s",
        priority: 21319,
        dims: &[dim("metadata").incremental(|s: &Values| s.get(3))],
        ..CHART
    },
    ChartDef {
        id: "smb_share_{}_files_opened",
        context: "smb.server_shares_files_opened",
        title: "Files opened on the SMB share",
        units: "files/s",
        priority: 21320,
        dims: &[dim("opened").incremental(|s: &Values| s.get(4))],
        ..CHART
    },
    ChartDef {
        id: "smb_share_{}_tree_connects",
        context: "smb.server_shares_tree_connects",
        title: "Tree connects on the SMB share",
        units: "connections",
        priority: 21321,
        dims: &[dim("connects").absolute(|s: &Values| s.get(5))],
        ..CHART
    },
    ChartDef {
        id: "smb_share_{}_traffic",
        context: "smb.server_shares_traffic",
        type_id: "smb",
        family: "shares",
        title: "Traffic on the SMB share",
        units: "bytes/s",
        priority: 21322,
        dims: &[
            dim("received").incremental(|s: &Values| s.get(6)),
            dim("sent").scale(-1, 1).incremental(|s: &Values| s.get(7)),
        ],
        ..ChartDef::AREA
    },
];

struct Smb {
    open: Open,
    /// The query, and when it was opened.
    query: Option<(Box<dyn Query>, Duration)>,
    /// No query is opened before this.
    next_try: Duration,
    failures: u32,
    table: Table<Values>,
    shares: Devices<String, Charts<Values>>,
}

impl Smb {
    fn new(env: &Env, open: Open) -> Self {
        Self {
            open,
            query: None,
            next_try: Duration::ZERO,
            failures: 0,
            table: env.table(&CHARTS),
            shares: Devices::default(),
        }
    }
}

impl Module for Smb {
    fn collect(&mut self, cx: &Cx<'_>) -> Result<(), Failure> {
        let now = cx.tick.uptime;
        if self.query.is_none() {
            if now < self.next_try {
                return Ok(());
            }
            match (self.open)() {
                Ok(query) => self.query = Some((query, now)),
                // the server service is stopped, or there is none: the charts that exist get gaps
                Err(error) => {
                    tracing::debug!("cannot read the SMB shares: {error}");
                    self.next_try = now + AGAIN;
                    return Ok(());
                }
            }
        }
        let Some((query, opened_at)) = &mut self.query else {
            return Ok(());
        };
        let opened_at = *opened_at;
        // an error says nothing about which shares there are
        let rows = match query.read() {
            Ok(rows) => rows,
            Err(error) => {
                self.failures += 1;
                if self.failures >= FAILURES {
                    self.query = None;
                    self.failures = 0;
                }
                return Err(Failure::Skip(error.to_string()));
            }
        };
        self.failures = 0;
        let Self { table, shares, .. } = self;
        shares.scan(|shares| {
            for (name, values) in &rows {
                if name.is_empty() || name.eq_ignore_ascii_case("_Total") {
                    continue;
                }
                let new = || table.charts(Instance::new(name).sanitized().label("share", name));
                let charts = shares.visit(name, new);
                charts.update(cx, &Values::of(values));
            }
            Ok::<(), Failure>(())
        })?;
        // a counter that could not be added to the query is tried again with a new one
        let silent = |at| {
            rows.values()
                .all(|row| row.get(at).is_none_or(Option::is_none))
        };
        if !rows.is_empty() && now >= opened_at + AGAIN && (0..COUNTERS.len()).any(silent) {
            self.query = None;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;
