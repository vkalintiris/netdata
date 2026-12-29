// SPDX-License-Identifier: GPL-3.0-or-later
//! `netdata-meta.db`: the charts of all nodes, with their dimensions and labels. C still writes them.
//!
//! An Agent that starts loads the charts and dimensions of each node, many nodes at a time. The labels of a chart that is no longer
//! collected are read when a query needs them.
use crate::{connection::File, database::Readers, failure::Failure, loose, told, work::Work};
use rusqlite::Row;
use std::{
    fs,
    path::Path,
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};
use uuid::Uuid;

/// How long the end of the Agent waits for a thread that reads.
const PATIENCE: Duration = Duration::from_secs(3);

/// The texts are bytes, since collectors send them.
#[derive(Debug, PartialEq)]
pub struct Chart<'a> {
    pub uuid: [u8; 16],
    /// Type and id, as `system.cpu`.
    pub id: Option<&'a [u8]>,
    pub name: Option<&'a [u8]>,
    pub context: Option<&'a [u8]>,
    pub title: Option<&'a [u8]>,
    pub units: Option<&'a [u8]>,
    pub family: Option<&'a [u8]>,
    pub priority: i64,
    /// In seconds.
    pub update_every: i64,
    pub chart_type: i64,
}

#[derive(Debug, PartialEq)]
pub struct Dimension<'a> {
    pub uuid: [u8; 16],
    pub id: Option<&'a [u8]>,
    pub name: Option<&'a [u8]>,
    /// The type and id of its chart.
    pub chart: Option<&'a [u8]>,
    pub context: Option<&'a [u8]>,
    pub algorithm: i64,
    pub is_hidden: bool,
    /// Of two dimensions, the one that was made later has the larger number.
    pub order: i64,
}

#[derive(Debug, PartialEq)]
pub struct Label<'a> {
    pub key: Option<&'a [u8]>,
    pub value: Option<&'a [u8]>,
    pub source: i64,
}

/// The file. There is one value for the life of the Agent.
pub struct Charts {
    /// None for tests, which have no file: then nothing is stored.
    readers: Option<Readers>,
    is_marked: AtomicBool,
}

impl Charts {
    /// Opens nothing yet.
    pub fn new(directory: Option<&Path>) -> Self {
        let path = directory.map(|directory| directory.join("netdata-meta.db"));
        Self {
            readers: path.map(Readers::new),
            is_marked: AtomicBool::new(false),
        }
    }

    /// Gives those of a node to `visit`, until it says `false`. Returns whether these were all.
    pub fn of_host(
        &self,
        host: &[u8; 16],
        mut visit: impl FnMut(&Chart<'_>) -> bool,
    ) -> Result<bool, Failure> {
        self.with_uuids(
            "charts",
            "SELECT c.chart_id, c.type||'.'||c.id, c.name, c.context, c.title, c.unit, c.priority, \
             c.update_every, c.chart_type, c.family FROM chart c WHERE c.host_id = ? AND c.chart_id IS NOT NULL",
            host,
            |uuid, row| {
                let [id, name, context, title, units, family] =
                    [1, 2, 3, 4, 5, 9].map(|column| loose::bytes(row, column));
                visit(&Chart {
                    uuid,
                    id,
                    name,
                    context,
                    title,
                    units,
                    family,
                    priority: loose::integer(row, 6),
                    update_every: loose::integer(row, 7),
                    chart_type: loose::integer(row, 8),
                })
            },
        )
    }

    /// As [`Charts::of_host`]. They come chart by chart, and those of a chart in the order in which they were made, which is the one
    /// that users see.
    pub fn dimensions_of_host(
        &self,
        host: &[u8; 16],
        mut visit: impl FnMut(&Dimension<'_>) -> bool,
    ) -> Result<bool, Failure> {
        // CROSS JOIN: the charts are the outer loop, so both orders come from the indexes. To sort all dimensions of a large node
        // takes more memory than SQLite may have.
        self.with_uuids(
            "dimensions",
            "SELECT d.dim_id, d.id, d.name, CASE WHEN INSTR(d.options,'hidden') > 0 THEN 1 ELSE 0 END, \
             c.type||'.'||c.id, c.context, d.algorithm, d.rowid FROM chart c CROSS JOIN dimension d \
             WHERE c.host_id = ? AND d.chart_id = c.chart_id AND d.dim_id IS NOT NULL \
             ORDER BY c.rowid ASC, d.rowid ASC",
            host,
            |uuid, row| {
                let [id, name, chart, context] = [1, 2, 4, 5].map(|column| loose::bytes(row, column));
                visit(&Dimension {
                    uuid,
                    id,
                    name,
                    chart,
                    context,
                    algorithm: loose::integer(row, 6),
                    is_hidden: loose::integer(row, 3) != 0,
                    order: loose::integer(row, 7),
                })
            },
        )
    }

    /// The [`Dimension::order`] of a dimension, if it is stored. It can be asked while the dimensions are visited.
    pub fn order_of_dimension(&self, dimension: &[u8; 16]) -> Result<Option<i64>, Failure> {
        let mut order = None;
        let sql = "SELECT rowid FROM dimension WHERE dim_id = ?";
        self.all(sql, dimension, |row| {
            order = Some(loose::integer(row, 0));
            true
        })?;
        Ok(order)
    }

    /// Gives the labels of a chart to `visit`, until it says `false`. Returns whether these were all.
    pub fn labels(
        &self,
        chart: &[u8; 16],
        mut visit: impl FnMut(&Label<'_>) -> bool,
    ) -> Result<bool, Failure> {
        let sql = "SELECT l.label_key, l.label_value, l.source_type FROM chart_label l WHERE l.chart_id = ?";
        self.all(sql, chart, |row| {
            let [key, value] = [0, 1].map(|column| loose::bytes(row, column));
            visit(&Label {
                key,
                value,
                source: loose::integer(row, 2),
            })
        })
    }

    /// Nothing is read from now on.
    pub fn close(&self) {
        let Some(readers) = &self.readers else { return };
        if !readers.close(Instant::now() + PATIENCE) {
            let name = readers.file().name();
            told::warning(&format!("SQL: {name}: a thread still reads it"));
        }
    }

    /// Rows of `what`, whose first column is their UUID. No Agent writes one without: such a row is left out.
    fn with_uuids(
        &self,
        what: &str,
        sql: &'static str,
        host: &[u8; 16],
        mut visit: impl FnMut([u8; 16], &Row<'_>) -> bool,
    ) -> Result<bool, Failure> {
        let mut bad = 0;
        let result = self.all(sql, host, |row| {
            let uuid = loose::uuid(row, 0);
            bad += u32::from(uuid.is_none());
            uuid.is_none_or(|uuid| visit(uuid, row))
        });
        if bad > 0 {
            let host = Uuid::from_bytes(*host);
            told::error(&format!(
                "SQL: netdata-meta.db: {bad} {what} of node {host} have no valid UUID and are left out"
            ));
        }
        result
    }

    fn all(
        &self,
        sql: &'static str,
        of: &[u8; 16],
        mut visit: impl FnMut(&Row<'_>) -> bool,
    ) -> Result<bool, Failure> {
        let Some(readers) = &self.readers else {
            return Ok(true);
        };
        let mut are_all = true;
        let work = |work: &Work<'_>| {
            work.each(sql, [of], |row| {
                are_all = visit(row);
                are_all
            })
        };
        let result = readers.read(work);
        if let Err(failure) = result {
            self.mark(readers.file(), failure);
        }
        result.map(|()| are_all)
    }

    /// Has the next start repair a damaged file, or set it aside if it is none of SQLite. C does that.
    fn mark(&self, file: &File, failure: Failure) {
        let (name, what) = match failure {
            Failure::Damaged => (".netdata-meta.db.recover", "repairs it"),
            Failure::NotADatabase => (".netdata-meta.db.delete", "makes a new one"),
            _ => return,
        };
        if self.is_marked.swap(true, Ordering::Relaxed) {
            return;
        }
        let mark = file.path().with_file_name(name);
        let mut options = fs::OpenOptions::new();
        options.write(true).create(true).truncate(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        let name = file.name();
        match options.open(&mark) {
            Ok(_) => told::error(&format!(
                "SQL: {name} is damaged. The next start of the Agent {what}."
            )),
            Err(error) => {
                self.is_marked.store(false, Ordering::Relaxed);
                let mark = mark.display();
                told::error(&format!(
                    "SQL: {name} is damaged, and the next start of the Agent will not know it: {mark}: {error}"
                ));
            }
        }
    }
}

#[cfg(test)]
mod tests;
