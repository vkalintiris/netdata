// SPDX-License-Identifier: GPL-3.0-or-later
//! Deletes from `netdata-meta.db` what the Agent has no use for: dimensions without stored samples, charts without dimensions, labels
//! without a chart, and what is left of nodes in the tables of the alerts.
//!
//! It deletes data of users, so what cannot be read, or what the Agent cannot tell, stays, and is looked at again later.
//!
//! A dimension can come back with its UUID. Three things keep its row:
//! - The Agent is asked in the transaction that deletes, and keeps those that are in memory, with samples or without. So nothing that
//!   can take long lies between the answer and the end of it: not the wait for other threads that write, nor for another program that
//!   has the file.
//! - Only the thread that calls this stores dimensions. So one that comes back after the question is stored after the transaction.
//! - The caller deletes what was queued before it stores. One that is freed and comes back while it stores is deleted by the next
//!   call only if there is no storage engine that could tell: then its samples go with the Agent anyway.
use crate::{failure::Failure, interface::Leftover, loose, meta::Meta, settings, told, work::Work};
use rusqlite::types::ValueRef;
use std::{
    fs,
    time::{Duration, Instant},
};

/// So many rows are one transaction. Others wait for their turn meanwhile.
const PART: usize = 256;

/// The first look comes so long after the start of the Agent.
const FIRST_S: i64 = 1800;

/// After so much time a pass lets other work go on.
const SLICE: Duration = Duration::from_secs(5);

const SHRINK_EVERY_S: i64 = 60;

/// How much longer than its limit in the settings the log may get before the clean-up of contexts pauses.
const LOG_LIMITS: i64 = 10;

impl Leftover {
    /// For one line of the log, and for the other.
    fn names(self) -> (&'static str, &'static str) {
        match self {
            Self::Dimensions => ("Dimension", "Dimensions"),
            Self::Charts => ("Chart", "Charts"),
            Self::ChartLabels => ("Chart label", "Chart labels"),
        }
    }

    fn last_row(self) -> &'static str {
        match self {
            Self::Dimensions => "SELECT MAX(rowid) FROM dimension",
            Self::Charts => "SELECT MAX(rowid) FROM chart",
            Self::ChartLabels => "SELECT MAX(rowid) FROM chart_label",
        }
    }

    /// The next rows of a pass.
    fn rows(self) -> &'static str {
        match self {
            Self::Dimensions => {
                "SELECT rowid, dim_id FROM dimension WHERE rowid > ? AND rowid <= ? ORDER BY rowid LIMIT ?"
            }
            Self::Charts => {
                "SELECT rowid, chart_id FROM chart WHERE rowid > ? AND rowid <= ? ORDER BY rowid LIMIT ?"
            }
            Self::ChartLabels => {
                "SELECT rowid, chart_id FROM chart_label WHERE rowid > ? AND rowid <= ? ORDER BY rowid LIMIT ?"
            }
        }
    }

    fn repeat_s(self) -> i64 {
        match self {
            Self::Dimensions | Self::Charts => 60,
            Self::ChartLabels => 3600,
        }
    }

    /// When all rows are looked at again. `None`: once in the life of the Agent is enough.
    fn again_s(self) -> Option<i64> {
        (self == Self::Dimensions).then_some(7 * 86400)
    }

    /// Deletes those of these rows that are left over, and returns how many.
    fn delete(self, meta: &Meta, uuids: &[[u8; 16]]) -> Result<usize, Failure> {
        // The question and the deletion are one statement: a failure of the first cannot become the second.
        let sql = match self {
            Self::Dimensions => return delete_dimensions(meta, uuids, false),
            Self::Charts => {
                "DELETE FROM chart WHERE chart_id = ?1 \
                 AND NOT EXISTS (SELECT 1 FROM dimension WHERE chart_id = ?1) RETURNING 1"
            }
            Self::ChartLabels => {
                "DELETE FROM chart_label WHERE chart_id = ?1 \
                 AND NOT EXISTS (SELECT 1 FROM chart WHERE chart_id = ?1) RETURNING 1"
            }
        };
        meta.write(|work| {
            let mut deleted = 0;
            for uuid in uuids {
                work.each(sql, [uuid], |_| {
                    deleted += 1;
                    true
                })?;
            }
            Ok(deleted)
        })
    }
}

/// Goes through the rows of a table that are there when it begins, some seconds at a time.
struct Pass {
    what: Leftover,
    /// When it goes on, in seconds. `None` before the first call.
    next_s: Option<i64>,
    /// The rows up to this one are done.
    place: i64,
    /// The last row. `None` between two passes.
    last: Option<i64>,
    is_over: bool,
}

impl Pass {
    const fn new(what: Leftover) -> Self {
        Self {
            what,
            next_s: None,
            place: 0,
            last: None,
            is_over: false,
        }
    }

    /// Whether there are rows to look at now.
    fn is_due(&mut self, meta: &Meta) -> bool {
        if self.is_over {
            return false;
        }
        let now_s = told::time_of_day_s();
        let next_s = *self.next_s.get_or_insert(now_s.saturating_add(FIRST_S));
        if next_s > now_s {
            return false;
        }
        let (name, _) = self.what.names();
        let last = match self.last {
            Some(last) => last,
            None => {
                let Ok(last) = number(meta, self.what.last_row()) else {
                    // An empty table would end the pass.
                    self.next_s = Some(now_s.saturating_add(self.what.repeat_s()));
                    return false;
                };
                told::info(&format!(
                    "{name} metadata check has been scheduled to run (max id = {last})"
                ));
                *self.last.insert(last)
            }
        };
        if self.place < last {
            return true;
        }
        told::info(&format!("{name} metadata check completed"));
        match self.what.again_s() {
            Some(again_s) => {
                self.next_s = Some(now_s.saturating_add(again_s));
                (self.place, self.last) = (0, None);
            }
            None => self.is_over = true,
        }
        false
    }

    /// Goes on until `most` is over, or `goes_on` says no, or something fails. The next slice begins where this one ended.
    fn slice(&mut self, meta: &Meta, goes_on: &dyn Fn() -> bool, most: Duration) {
        let Some(last) = self.last else { return };
        let began = Instant::now();
        let (mut checked, mut deleted) = (0, 0);
        while self.place < last && goes_on() {
            // the log has what does not work
            let Ok(part) = self.part(meta, last) else {
                break;
            };
            self.place = part.place;
            checked += part.checked;
            deleted += part.deleted;
            if began.elapsed() > most {
                break;
            }
        }
        let repeat_s = self.what.repeat_s();
        self.next_s = Some(told::time_of_day_s().saturating_add(repeat_s));
        let (_, name) = self.what.names();
        told::debug(&format!(
            "{name} checked {checked}, deleted {deleted}. Checks will resume in {repeat_s} seconds"
        ));
    }

    fn part(&self, meta: &Meta, last: i64) -> Result<Part, Failure> {
        let mut uuids = Vec::with_capacity(PART);
        // without a row, the last ones are gone since the pass began
        let mut place = last;
        meta.read(|work| {
            work.each(self.what.rows(), (self.place, last, PART as i64), |row| {
                place = loose::integer(row, 0);
                // a row with something else for a UUID stays
                uuids.extend(loose::uuid(row, 1));
                true
            })
        })?;
        let deleted = self.what.delete(meta, &uuids)?;
        Ok(Part {
            place,
            checked: uuids.len(),
            deleted,
        })
    }
}

/// What was done with some rows.
struct Part {
    place: i64,
    checked: usize,
    deleted: usize,
}

/// How far the clean-up is.
pub(crate) struct CleanUp {
    dimensions: Pass,
    charts: Pass,
    labels: Pass,
    shrink_after_s: i64,
}

impl CleanUp {
    pub(crate) const fn new() -> Self {
        Self {
            dimensions: Pass::new(Leftover::Dimensions),
            charts: Pass::new(Leftover::Charts),
            labels: Pass::new(Leftover::ChartLabels),
            shrink_after_s: 0,
        }
    }

    /// What [`CleanUp::go_on`] should go through now, only one at a time.
    pub(crate) fn due(&mut self, meta: &Meta) -> Option<Leftover> {
        let mut passes = [&mut self.dimensions, &mut self.charts, &mut self.labels].into_iter();
        passes.find_map(|pass| pass.is_due(meta).then_some(pass.what))
    }

    /// Goes through these rows for some seconds, or until `goes_on` says no.
    pub(crate) fn go_on(&mut self, meta: &Meta, what: Leftover, goes_on: &dyn Fn() -> bool) {
        let pass = match what {
            Leftover::Dimensions => &mut self.dimensions,
            Leftover::Charts => &mut self.charts,
            Leftover::ChartLabels => &mut self.labels,
        };
        pass.slice(meta, goes_on, SLICE);
    }

    /// Gives free pages back to the disk, if there are many, at most once a minute.
    pub(crate) fn shrink(&mut self, meta: &Meta) {
        let now_s = told::time_of_day_s();
        if self.shrink_after_s > now_s {
            return;
        }
        self.shrink_after_s = now_s.saturating_add(SHRINK_EVERY_S);
        // the log has what does not work
        let _ = meta.shrink();
    }
}

/// Deletes the rows of these dimensions, and with the last one of a chart that chart and its labels. `are_gone`: the caller knows that
/// none has samples. Otherwise the Agent is asked, and those stay that have some or may get some, or of which it cannot tell. Returns how many it
/// deleted, all in one transaction.
fn delete_dimensions(meta: &Meta, uuids: &[[u8; 16]], are_gone: bool) -> Result<usize, Failure> {
    if uuids.is_empty() {
        return Ok(0);
    }
    meta.write(|work| {
        let are_empty = match are_gone {
            true => vec![true; uuids.len()],
            false => told::are_empty(uuids),
        };
        let mut deleted = 0;
        for (uuid, _) in uuids
            .iter()
            .zip(are_empty)
            .filter(|(_, is_empty)| *is_empty)
        {
            work.run("DELETE FROM dimension WHERE dim_id = ?", [uuid])?;
            deleted += 1;
        }
        Ok(deleted)
    })
}

/// Deletes the rows of dimensions that the Agent freed. For `are_gone` see [`delete_dimensions`]. What fails is not tried again here,
/// because the dimension may be back by then: the next pass over all dimensions finds it.
pub(crate) fn delete_freed_dimensions(
    meta: &Meta,
    uuids: &[[u8; 16]],
    are_gone: bool,
    goes_on: &dyn Fn() -> bool,
) {
    for part in uuids.chunks(PART) {
        if !goes_on() {
            return;
        }
        // the log has what does not work
        let _ = delete_dimensions(meta, part, are_gone);
    }
}

/// Has the charts of these contexts, each with the UUID of its node, looked at by [`clean_contexts`].
pub(crate) fn schedule_contexts(
    meta: &Meta,
    contexts: &[([u8; 16], &[u8])],
    goes_on: &dyn Fn() -> bool,
) {
    let now_s = told::time_of_day_s();
    for part in contexts.chunks(PART) {
        if !goes_on() {
            return;
        }
        // the log has what does not work
        let _ = meta.write(|work| {
            part.iter().try_for_each(|(host, context)| {
                work.run(
                    "INSERT INTO ctx_metadata_cleanup (host_id, context, date_created) VALUES (?, ?, ?) \
                     ON CONFLICT DO UPDATE SET date_created = excluded.date_created",
                    (host, ValueRef::Text(context), now_s),
                )
            })
        });
    }
}

/// Deletes the dimensions without samples of the contexts of this node that wait for it. A context waits until all of its dimensions
/// were looked at: it stays when something fails, when `goes_on` says no, or when the log gets too long.
pub(crate) fn clean_contexts(meta: &Meta, host: &[u8; 16], goes_on: &dyn Fn() -> bool) {
    // the log has what does not work
    let _ = try_clean_contexts(meta, host, goes_on);
}

fn try_clean_contexts(
    meta: &Meta,
    host: &[u8; 16],
    goes_on: &dyn Fn() -> bool,
) -> Result<(), Failure> {
    let mut contexts = Vec::new();
    meta.read(|work| {
        let sql = "SELECT id FROM ctx_metadata_cleanup WHERE host_id = ?";
        work.each(sql, [host], |row| {
            contexts.push(loose::integer(row, 0));
            true
        })
    })?;
    if contexts.is_empty() {
        return Ok(());
    }
    let node = uuid::Uuid::from_bytes(*host);
    let count = contexts.len();
    told::debug(&format!(
        "Verifying the retention of {count} contexts for host {node}"
    ));

    let (mut dimensions, mut are_all) = (Vec::new(), true);
    meta.read(|work| {
        work.each(
            "SELECT d.dim_id FROM chart c, dimension d WHERE c.host_id = ?1 AND d.chart_id = c.chart_id \
             AND ifnull(c.context, '') IN (SELECT context FROM ctx_metadata_cleanup WHERE host_id = ?1)",
            [host],
            |row| {
                dimensions.extend(loose::uuid(row, 0));
                are_all = goes_on();
                are_all
            },
        )
    })?;

    let may_go_on = || are_all && goes_on() && has_short_log(meta);
    let (mut checked, mut deleted) = (0, 0);
    let mut clean = || {
        for part in dimensions.chunks(PART) {
            if !may_go_on() {
                return Ok(false);
            }
            deleted += delete_dimensions(meta, part, false)?;
            checked += part.len();
        }
        for part in contexts.chunks(PART) {
            if !may_go_on() {
                return Ok(false);
            }
            meta.write(|work| {
                let sql = "DELETE FROM ctx_metadata_cleanup WHERE id = ?";
                part.iter().try_for_each(|id| work.run(sql, [id]))
            })?;
        }
        Ok(true)
    };
    let result = clean();
    let end = match result {
        Ok(true) => "",
        _ => ", interrupted",
    };
    told::debug(&format!(
        "Verified the contexts of host {node} (Checked {checked} metrics and removed {deleted}){end}"
    ));
    result.map(|_| ())
}

/// Whether the deletions may make the log of the file longer.
pub(crate) fn has_short_log(meta: &Meta) -> bool {
    let mut log = meta.file().path().as_os_str().to_owned();
    log.push("-wal");
    let size = fs::metadata(log).map_or(-1, |log| log.len().cast_signed());
    size <= settings::get()
        .journal_size_limit
        .saturating_mul(LOG_LIMITS)
}

/// Deletes what is left of nodes, and of alerts, in the tables of the alerts.
pub(crate) fn clean_health(meta: &Meta) {
    for sql in [
        "DELETE FROM health_log WHERE host_id NOT IN (SELECT host_id FROM host)",
        "DELETE FROM health_log_detail WHERE health_log_id NOT IN (SELECT health_log_id FROM health_log)",
        "DELETE FROM alert_version WHERE health_log_id NOT IN (SELECT health_log_id FROM health_log)",
        "DELETE FROM alert_queue WHERE host_id NOT IN (SELECT host_id FROM host)",
    ] {
        // the log has what does not work, and the others may
        let _ = meta.write(|work| work.run(sql, []));
    }
}

/// The number that is the answer.
fn number(meta: &Meta, sql: &'static str) -> Result<i64, Failure> {
    let mut number = 0;
    meta.read(|work: &Work<'_>| {
        work.each(sql, [], |row| {
            number = loose::integer(row, 0);
            true
        })
    })?;
    Ok(number)
}

#[cfg(test)]
mod tests;
