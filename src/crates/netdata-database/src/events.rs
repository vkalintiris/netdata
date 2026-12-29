// SPDX-License-Identifier: GPL-3.0-or-later
//! `netdata-meta.db`: how long the starts and the ends of the Agent took.
use crate::{failure::Failure, interface::AgentEvent, loose, meta::Meta};
use rusqlite::{params, types::ValueRef};
use std::sync::OnceLock;

const KEEP_S: i64 = 30 * 86_400;

/// What the events of each kind usually take.
#[derive(Default)]
pub(crate) struct Medians {
    of_starts: OnceLock<u64>,
    of_ends: OnceLock<u64>,
}

impl Meta {
    /// Stores that something happened with this version of the Agent. `value`: how long it took.
    pub fn add_agent_event(
        &self,
        event: AgentEvent,
        version: &[u8],
        value: i64,
        now_s: i64,
    ) -> Result<(), Failure> {
        self.write(|work| {
            work.run(
                "INSERT INTO agent_event_log (event_type, version, value, date_created) VALUES (?, ?, ?, ?)",
                params![event as i64, ValueRef::Text(version), value, now_s],
            )
        })
    }

    /// Deletes the old ones.
    pub fn clean_agent_events(&self, now_s: i64) -> Result<(), Failure> {
        let sql = "DELETE FROM agent_event_log WHERE date_created < ?";
        self.write(|work| work.run(sql, [now_s - KEEP_S]))
    }

    /// How long such an event usually takes, 0 if nobody knows. Only the first call for a kind reads it, and all others get the same:
    /// threads ask that may not wait for the disk.
    pub fn median_of_agent_event(&self, event: AgentEvent) -> u64 {
        let medians = self.medians();
        let median = match event {
            AgentEvent::Start => &medians.of_starts,
            AgentEvent::End => &medians.of_ends,
        };
        *median.get_or_init(|| self.read_median(event).unwrap_or_default())
    }

    fn read_median(&self, event: AgentEvent) -> Result<u64, Failure> {
        let mut median = 0;
        self.read(|work| {
            work.each(
                "SELECT AVG(value) FROM (SELECT value FROM agent_event_log WHERE event_type = ?1 ORDER BY value \
                 LIMIT 2 - (SELECT COUNT(*) FROM agent_event_log WHERE event_type = ?1) % 2 \
                 OFFSET (SELECT (COUNT(*) - 1) / 2 FROM agent_event_log WHERE event_type = ?1))",
                [event as i64],
                |row| {
                    median = loose::integer(row, 0).cast_unsigned();
                    true
                },
            )
        })?;
        Ok(median)
    }
}

#[cfg(test)]
mod tests;
