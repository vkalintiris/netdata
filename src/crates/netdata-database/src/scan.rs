// SPDX-License-Identifier: GPL-3.0-or-later
//! `netdata-meta.db`: METASYNC stores the charts of a node, with their dimensions and labels.
//!
//! After a start of the Agent these are all charts of all nodes, hundreds of thousands on a large one. So many rows are one
//! transaction, in which others write when they have to. C calls for each row, since only it knows what is new, and it has to know
//! which row is not stored.
use crate::{connection::Writer, failure::Failure, meta::Meta, told, turns::Turn, work::Work};
use rusqlite::{params, types::ValueRef};
use std::sync::Arc;

/// At the end of the Agent a scan commits after so many charts, dimensions and sets of labels. When SQLite writes a page twice in a
/// transaction, its COMMIT writes to all later pages of the log again. After a minute on a slow disk that takes much of the time that
/// is left. With fewer rows more pages are written twice.
const ROWS_AT_THE_END: u32 = 5000;

/// A chart as the Agent has it now. The texts are bytes, since collectors send them.
#[derive(Clone, Copy, Debug)]
pub struct Chart<'a> {
    pub uuid: [u8; 16],
    /// Its type, the `system` of `system.cpu`.
    pub kind: &'a [u8],
    /// The `cpu` of `system.cpu`.
    pub id: &'a [u8],
    /// Without the type, as the id. Empty if it has none.
    pub name: &'a [u8],
    pub family: &'a [u8],
    pub context: &'a [u8],
    pub title: &'a [u8],
    pub units: &'a [u8],
    pub plugin: &'a [u8],
    pub module: &'a [u8],
    pub priority: i64,
    /// In seconds.
    pub update_every: i64,
    pub chart_type: i64,
    pub memory_mode: i64,
    /// How many samples of a dimension are in memory.
    pub entries: i64,
}

#[derive(Clone, Copy, Debug)]
pub struct Dimension<'a> {
    pub uuid: [u8; 16],
    /// The UUID of its chart.
    pub chart: [u8; 16],
    pub id: &'a [u8],
    pub name: &'a [u8],
    pub multiplier: i64,
    pub divisor: i64,
    pub algorithm: i64,
    pub is_hidden: bool,
}

#[derive(Clone, Copy, Debug)]
pub struct Label<'a> {
    pub key: &'a [u8],
    pub value: &'a [u8],
    /// Who set it.
    pub source: i64,
}

/// Stores the charts of one node. Its thread has the turn of who writes from the begin to the end, so it MUST NOT write the file in
/// another way meanwhile.
#[must_use = "only its end says whether the rows are stored"]
pub struct Scan {
    meta: Arc<Meta>,
    host: [u8; 16],
    turn: Option<Turn>,
    /// How often something was stored since the last commit.
    rows: u32,
    /// Rows are gone after it was said that they are stored.
    has_lost_rows: bool,
}

impl Meta {
    /// Begins to store charts of this node. Waits while others write, and while the log is long.
    pub fn scan(self: &Arc<Self>, host: &[u8; 16]) -> Result<Scan, Failure> {
        let turn = self.patient_turn()?;
        // when it is closed, each row would fail
        self.in_turn(|_| Ok(()))?;
        Ok(Scan {
            turn: Some(turn),
            meta: Arc::clone(self),
            host: *host,
            rows: 0,
            has_lost_rows: false,
        })
    }
}

impl Scan {
    /// What is there of the chart gets the new values. It stays with its node.
    pub fn store_chart(&mut self, chart: &Chart<'_>) -> Result<(), Failure> {
        let host = self.host;
        self.store(|work| {
            work.run(
                "INSERT INTO chart (chart_id, host_id, type, id, name, family, context, title, unit, plugin, module, priority, \
                 update_every, chart_type, memory_mode, history_entries) \
                 VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?) \
                 ON CONFLICT(chart_id) DO UPDATE SET type=excluded.type, id=excluded.id, name=excluded.name, \
                 family=excluded.family, context=excluded.context, title=excluded.title, unit=excluded.unit, \
                 plugin=excluded.plugin, module=excluded.module, priority=excluded.priority, \
                 update_every=excluded.update_every, chart_type=excluded.chart_type, memory_mode=excluded.memory_mode, \
                 history_entries=excluded.history_entries",
                params![
                    chart.uuid,
                    host,
                    ValueRef::Text(chart.kind),
                    ValueRef::Text(chart.id),
                    text_or_null(chart.name),
                    ValueRef::Text(chart.family),
                    ValueRef::Text(chart.context),
                    ValueRef::Text(chart.title),
                    ValueRef::Text(chart.units),
                    ValueRef::Text(chart.plugin),
                    ValueRef::Text(chart.module),
                    chart.priority,
                    chart.update_every,
                    chart.chart_type,
                    chart.memory_mode,
                    chart.entries,
                ],
            )
        })
    }

    /// Those that the chart does not have any more stay. After a failure some may be stored, and all have to come again.
    pub fn store_labels<'a>(
        &mut self,
        chart: &[u8; 16],
        mut labels: impl Iterator<Item = Label<'a>>,
    ) -> Result<(), Failure> {
        let now_s = told::time_of_day_s();
        self.store(|work| {
            labels.try_for_each(|label| {
                work.run(
                    "INSERT INTO chart_label (chart_id, source_type, label_key, label_value, date_created) \
                     VALUES (?, ?, ?, ?, ?) ON CONFLICT (chart_id, label_key) DO UPDATE SET \
                     source_type = excluded.source_type, label_value = excluded.label_value, \
                     date_created = excluded.date_created",
                    params![
                        chart,
                        label.source,
                        ValueRef::Text(label.key),
                        ValueRef::Text(label.value),
                        now_s,
                    ],
                )
            })
        })
    }

    /// What is there of the dimension gets the new values. It stays with its chart, and in the order in which they were made.
    pub fn store_dimension(&mut self, dimension: &Dimension<'_>) -> Result<(), Failure> {
        self.store(|work| {
            work.run(
                "INSERT INTO dimension (dim_id, chart_id, id, name, multiplier, divisor, algorithm, options) \
                 VALUES (?, ?, ?, ?, ?, ?, ?, ?) \
                 ON CONFLICT(dim_id) DO UPDATE SET id=excluded.id, name=excluded.name, multiplier=excluded.multiplier, \
                 divisor=excluded.divisor, algorithm=excluded.algorithm, options=excluded.options",
                params![
                    dimension.uuid,
                    dimension.chart,
                    ValueRef::Text(dimension.id),
                    ValueRef::Text(dimension.name),
                    dimension.multiplier,
                    dimension.divisor,
                    dimension.algorithm,
                    dimension.is_hidden.then_some("hidden"),
                ],
            )
        })
    }

    /// Lets those write who wait for it, if there are any. What was stored until then is a transaction of its own.
    pub fn let_others_write(&mut self) {
        if !self.meta.turn_is_wanted() {
            if self.rows >= ROWS_AT_THE_END && self.meta.keeps_log() {
                self.commit();
            }
            return;
        }
        self.commit();
        drop(self.turn.take());
        // it fails only for a thread that has the turn already
        self.turn = self.meta.patient_turn().ok();
    }

    /// Returns whether all rows are stored for which that was said. If not, nobody knows which.
    pub fn end(mut self) -> bool {
        self.commit();
        !self.has_lost_rows
    }

    /// A row that fails takes no other one with it, unless SQLite ends the transaction, for example when the disk is full. The next row
    /// begins another one then. So does the row after one that found the file locked by another program.
    fn store(
        &mut self,
        rows: impl FnOnce(&Work<'_>) -> Result<(), Failure>,
    ) -> Result<(), Failure> {
        let mut is_ended = false;
        self.rows += 1;
        let result = self.meta.in_turn(|writer| {
            let work = writer.work();
            if !writer.is_in_transaction() {
                work.run("BEGIN IMMEDIATE", [])?;
            }
            let result = rows(&work);
            is_ended = !writer.is_in_transaction();
            result
        });
        self.has_lost_rows |= is_ended;
        result
    }

    fn commit(&mut self) {
        self.rows = 0;
        let result = self.meta.in_turn(|writer| {
            if !writer.is_in_transaction() {
                return Ok(());
            }
            let result = writer.work().run("COMMIT", []);
            roll_back(writer);
            result
        });
        self.has_lost_rows |= result.is_err();
    }
}

impl Drop for Scan {
    /// Without its end nothing is stored since the last time that others could write.
    fn drop(&mut self) {
        let _ = self.meta.in_turn(|writer| {
            roll_back(writer);
            Ok(())
        });
    }
}

/// SQLite keeps a transaction whose COMMIT fails, for example while another program reads a file without a log. What others write now
/// would fail.
fn roll_back(writer: &Writer) {
    if writer.is_in_transaction() {
        // the log has what does not work
        let _ = writer.work().run("ROLLBACK", []);
    }
}

fn text_or_null(text: &[u8]) -> ValueRef<'_> {
    if text.is_empty() {
        return ValueRef::Null;
    }
    ValueRef::Text(text)
}

#[cfg(test)]
mod tests;
