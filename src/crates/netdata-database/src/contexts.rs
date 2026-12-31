// SPDX-License-Identifier: GPL-3.0-or-later
//! `context-meta.db`: the contexts of all nodes, as Netdata Cloud knows them.
//!
//! An Agent that starts loads them, so that a context without new data keeps its version. The threads that change a context hold its
//! lock and cannot wait for the disk, so what they store waits in a queue for the next flush.
use crate::{
    database::{Database, turn, turn_until},
    failure::Failure,
    interface::{Cache, Closing},
    loose, told,
};
use rusqlite::{params, types::ValueRef};
use std::{
    collections::HashMap,
    path::Path,
    sync::Mutex,
    time::{Duration, Instant},
};

const VERSION: u32 = 1;

const TABLE: &str = concat!(
    "CREATE TABLE IF NOT EXISTS context (host_id BLOB, id TEXT NOT NULL, version INT NOT NULL, title TEXT NOT NULL, ",
    "chart_type TEXT NOT NULL, unit TEXT NOT NULL, priority INT NOT NULL, first_time_t INT NOT NULL, ",
    "last_time_t INT NOT NULL, deleted INT NOT NULL, ",
    "family TEXT, PRIMARY KEY (host_id, id))"
);

/// What older Agents left. `VACUUM` gives the pages of deleted contexts back to the disk; the file is small.
const TIDY_UP: [&str; 3] = [
    "DROP TRIGGER IF EXISTS del_context1",
    "DROP TABLE IF EXISTS context_metadata_cleanup",
    "VACUUM",
];

/// The end of the Agent waits this long for another flush,
const PATIENCE_FOR_ANOTHER: Duration = Duration::from_secs(3);
/// and gives the last one this much time.
const PATIENCE_FOR_THE_LAST: Duration = Duration::from_secs(10);

/// How long the end of the Agent waits for a thread that uses the file.
const PATIENCE: Duration = Duration::from_secs(3);

/// A context of a node. The texts are bytes, since collectors send them.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Context<Text> {
    pub id: Option<Text>,
    /// In seconds, when it changed last.
    pub version: u64,
    pub title: Option<Text>,
    pub chart_type: Option<Text>,
    pub units: Option<Text>,
    pub family: Option<Text>,
    pub priority: u64,
    /// When its data begins, in seconds.
    pub first_s: u64,
    /// When its data ends, in seconds.
    pub last_s: u64,
    pub is_deleted: bool,
}

impl<Text> Context<Text> {
    /// The same with other texts.
    fn map<Other>(&self, change: impl Fn(&Text) -> Other) -> Context<Other> {
        let change = |text: &Option<Text>| text.as_ref().map(&change);
        Context {
            id: change(&self.id),
            version: self.version,
            title: change(&self.title),
            chart_type: change(&self.chart_type),
            units: change(&self.units),
            family: change(&self.family),
            priority: self.priority,
            first_s: self.first_s,
            last_s: self.last_s,
            is_deleted: self.is_deleted,
        }
    }
}

type Bytes = Box<[u8]>;

/// The file. There is one value for the life of the Agent.
pub struct Contexts {
    database: Database,
    queue: Mutex<Queue>,
    /// Who holds it writes what waited. So a newer change of a context never comes before an older one.
    flush: Mutex<()>,
}

#[derive(Default)]
struct Queue {
    /// Only the newest change of a context, since each replaces the whole row.
    changes: HashMap<([u8; 16], Bytes), Change>,
    next: u64,
    is_closed: bool,
    /// Whether the log says that changes came too late.
    is_told: bool,
}

struct Change {
    order: u64,
    /// `None`: the row is deleted.
    context: Option<Context<Bytes>>,
    /// The context was deleted, maybe before it came back: what is stored of its charts needs a look.
    was_deleted: bool,
}

impl Contexts {
    /// Opens the one in this directory. In memory without a directory, for tests.
    pub fn open(directory: Option<&Path>) -> Self {
        let path = match directory {
            Some(directory) => directory.join("context-meta.db"),
            None => ":memory:".into(),
        };
        let contexts = Self {
            database: Database::new(path),
            queue: Mutex::default(),
            flush: Mutex::default(),
        };
        // The log has what does not work. What is stored can be read all the same.
        let _ = contexts.database.open(VERSION, |work| {
            work.run_once(TABLE)?;
            TIDY_UP.iter().try_for_each(|sql| work.run_once(sql))
        });
        contexts
    }

    /// Gives those of a node to `visit`, until it says `false`. Returns whether these were all.
    pub fn of_host(
        &self,
        host: &[u8; 16],
        mut visit: impl FnMut(&Context<&[u8]>) -> bool,
    ) -> Result<bool, Failure> {
        let mut are_all = true;
        self.database.read(|work| {
            work.each(
                "SELECT id, version, title, chart_type, unit, priority, first_time_t, last_time_t, deleted, family \
                 FROM context c WHERE c.host_id = ?",
                [host],
                |row| {
                    let [id, title, chart_type, units, family] =
                        [0, 2, 3, 4, 9].map(|column| loose::bytes(row, column));
                    let number = |column| loose::integer(row, column).cast_unsigned();
                    are_all = visit(&Context {
                        id,
                        version: number(1),
                        title,
                        chart_type,
                        units,
                        family,
                        priority: number(5),
                        first_s: number(6),
                        last_s: number(7),
                        is_deleted: number(8) != 0,
                    });
                    are_all
                },
            )
        })?;
        Ok(are_all)
    }

    /// Stores the context with the next flush. It does not wait for the disk.
    pub fn queue_store(&self, host: &[u8; 16], context: &Context<&[u8]>) {
        let Some(id) = context.id else { return };
        let owned = context.map(|text| Bytes::from(*text));
        self.queue(host, id, Some(owned));
    }

    /// Deletes the row of the context with the next flush. It does not wait for the disk.
    pub fn queue_delete(&self, host: &[u8; 16], id: &[u8]) {
        self.queue(host, id, None);
    }

    fn queue(&self, host: &[u8; 16], id: &[u8], context: Option<Context<Bytes>>) {
        let key = (*host, id.into());
        let mut queue = turn(&self.queue);
        if queue.is_closed {
            let is_told = std::mem::replace(&mut queue.is_told, true);
            drop(queue);
            if !is_told {
                told::warning(
                    "SQL: context-meta.db: contexts change after the last flush, which is not stored",
                );
            }
            return;
        }
        let order = queue.next;
        queue.next += 1;
        let before = queue.changes.remove(&key);
        let was_deleted = context.is_none() || before.is_some_and(|before| before.was_deleted);
        let change = Change {
            order,
            context,
            was_deleted,
        };
        queue.changes.insert(key, change);
    }

    /// Writes what waited, in the order in which it came. `was_deleted` gets each context that was deleted, before its row changes.
    pub fn flush(&self, was_deleted: impl FnMut(&[u8; 16], &[u8])) {
        let _turn = turn(&self.flush);
        self.write(None, was_deleted);
    }

    /// The last flush, when the Agent ends. What cannot be written in time is lost, and what comes later too.
    pub fn flush_last(&self, was_deleted: impl FnMut(&[u8; 16], &[u8])) {
        let turn_of_mine = turn_until(&self.flush, Instant::now() + PATIENCE_FOR_ANOTHER);
        let until = match &turn_of_mine {
            Some(_) => Instant::now() + PATIENCE_FOR_THE_LAST,
            None => Instant::now(),
        };
        turn(&self.queue).is_closed = true;
        self.write(Some(until), was_deleted);
    }

    fn write(&self, until: Option<Instant>, mut was_deleted: impl FnMut(&[u8; 16], &[u8])) {
        let changes = std::mem::take(&mut turn(&self.queue).changes);
        let mut changes: Vec<_> = changes.into_iter().collect();
        changes.sort_unstable_by_key(|(_, change)| change.order);
        // without time, not even this: who has the turn may never end
        if until.is_some_and(|until| Instant::now() < until) && !changes.is_empty() {
            // copying the log takes long on a slow disk; without this the changes are stored all the same
            let _ = self
                .database
                .write(|writer| writer.work().run_once("PRAGMA wal_autocheckpoint=0"));
        }
        for (done, ((host, id), change)) in changes.iter().enumerate() {
            if until.is_some_and(|until| Instant::now() >= until) {
                let lost = changes.len() - done;
                told::warning(&format!(
                    "SQL: context-meta.db: there was no time to store {lost} changes of contexts"
                ));
                return;
            }
            if change.was_deleted {
                was_deleted(host, id);
            }
            // the log has what does not work, and the others may
            let _ = match &change.context {
                Some(context) => self.store(host, context),
                None => self.delete(host, id),
            };
        }
    }

    fn store(&self, host: &[u8; 16], context: &Context<Bytes>) -> Result<(), Failure> {
        self.database.write(|writer| {
            writer.work().run(
                "INSERT OR REPLACE INTO context \
                 (host_id, id, version, title, chart_type, unit, priority, first_time_t, last_time_t, deleted, family) \
                 VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
                params![
                    host,
                    text(context.id.as_deref()),
                    context.version.cast_signed(),
                    text(context.title.as_deref()),
                    text(context.chart_type.as_deref()),
                    text(context.units.as_deref()),
                    context.priority.cast_signed(),
                    context.first_s.cast_signed(),
                    context.last_s.cast_signed(),
                    context.is_deleted,
                    text(context.family.as_deref()),
                ],
            )
        })
    }

    fn delete(&self, host: &[u8; 16], id: &[u8]) -> Result<(), Failure> {
        self.database.write(|writer| {
            writer.work().run(
                "DELETE FROM context WHERE host_id = ? AND id = ?",
                params![host, text(Some(id))],
            )
        })
    }

    /// `None` while a thread writes, or when the file is closed.
    pub fn cache(&self) -> Option<Cache> {
        self.database.cache()
    }

    /// Nothing is stored or loaded from now on. `most`: for the disk.
    pub fn close(&self, most: Duration) -> Closing {
        self.database.close(PATIENCE, most)
    }
}

/// A text of SQLite from bytes that need not be UTF-8. As a blob, no `WHERE` would find it.
fn text(bytes: Option<&[u8]>) -> ValueRef<'_> {
    bytes.map_or(ValueRef::Null, ValueRef::Text)
}

#[cfg(test)]
mod tests;
