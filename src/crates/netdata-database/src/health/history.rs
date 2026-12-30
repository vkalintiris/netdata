// SPDX-License-Identifier: GPL-3.0-or-later
//! What the API says of the past, of all nodes.
use super::{Event, Id, columns_of_event, not_a_copy, text};
use crate::{failure::Failure, loose, meta::Meta};
use rusqlite::{Row, params};
use std::collections::HashSet;
use uuid::Uuid;

/// Which events are wanted.
#[derive(Clone, Copy, Debug)]
pub enum Which<'a> {
    /// Those with a [`Event::global`] in this range, the newest first, but not those between statuses that say nothing, as when an
    /// alert begins and is well.
    Of {
        nodes: &'a HashSet<[u8; 16]>,
        after: i64,
        before: i64,
        /// `None`: any.
        name: Option<&'a [u8]>,
        context: Option<&'a [u8]>,
    },
    /// The one with this [`Event::transition`].
    One(&'a [u8; 16]),
}

/// Of which alert an event is.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Whose {
    pub node: Id,
    pub alert: i64,
    pub context: Vec<u8>,
}

/// An event, before its columns are read. That takes longer than to find it, and most of a long history are only counted.
pub struct Found<'a, 'r>(&'a Row<'r>);

impl<'a> Found<'a, '_> {
    /// Its [`Event::transition`] and [`Event::global`].
    pub fn place(&self) -> (Id, i64) {
        (Event::transition(self.0), Event::global(self.0))
    }

    pub fn whole(&self) -> Event<'a> {
        Event::read(self.0)
    }

    /// Only what a user can filter by, and its ids. The rest is as if there were none.
    pub fn counted(&self) -> Event<'a> {
        Event::read_counted(self.0)
    }
}

macro_rules! events {
    ($condition:literal) => {
        concat!(
            "SELECT ",
            columns_of_event!(),
            " FROM health_log hl, health_log_detail hld LEFT JOIN alert_hash ah ON ah.hash_id = hl.config_hash_id \
             WHERE hl.health_log_id = hld.health_log_id ",
            not_a_copy!("hl"),
            $condition
        )
    };
}

impl Meta {
    /// Gives events to `visit`, also those of rules that are not known any more, until `is_over`, which is also asked while no row
    /// comes. It MUST NOT use a database.
    pub fn history(
        &self,
        which: Which<'_>,
        is_over: &dyn Fn() -> bool,
        mut visit: impl FnMut(&Found<'_, '_>),
    ) -> Result<(), Failure> {
        let visit = |row: &Row<'_>| {
            visit(&Found(row));
            true
        };
        self.read_until(is_over, |work| match which {
            Which::Of {
                nodes,
                after,
                before,
                name,
                context,
            } => {
                let nodes: Vec<_> = nodes
                    .iter()
                    .map(|node| format!("\"{}\"", Uuid::from_bytes(*node)))
                    .collect();
                let nodes = format!("[{}]", nodes.join(","));
                // The `+` keeps SQLite from reading all that these nodes ever had, to sort them by time.
                work.each(
                    events!(
                        "AND (hld.new_status > 2 OR hld.old_status > 2) AND hld.global_id BETWEEN ?1 AND ?2 \
                         AND +hl.host_id IN (SELECT unhex(value, '-') FROM json_each(?3)) \
                         AND (?4 IS NULL OR hl.name = ?4) AND (?5 IS NULL OR hl.chart_context = ?5) \
                         ORDER BY hld.global_id DESC"
                    ),
                    params![after, before, nodes, text(name), text(context)],
                    visit,
                )
            }
            Which::One(transition) => {
                work.each(events!("AND hld.transition_id = ?"), [transition], visit)
            }
        })
    }

    /// Of which alert the event with this [`Event::transition`] is, also when its rule is not known any more.
    pub fn alert_of_event(&self, transition: &[u8; 16]) -> Result<Vec<Whose>, Failure> {
        let mut found = Vec::new();
        self.read(|work| {
            work.each(
                concat!(
                    "SELECT hld.alarm_id, hl.host_id, hl.chart_context FROM health_log_detail hld, health_log hl \
                     WHERE hld.transition_id = ? AND hld.health_log_id = hl.health_log_id",
                    not_a_copy!("hl")
                ),
                [transition],
                |row| {
                    found.push(Whose {
                        alert: loose::integer(row, 0),
                        node: Id::read(row, 1),
                        context: loose::text_of_c(row, 2).unwrap_or_default().into(),
                    });
                    true
                },
            )
        })?;
        Ok(found)
    }
}
