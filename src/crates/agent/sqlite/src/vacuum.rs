// SPDX-License-Identifier: GPL-3.0-or-later
//! Gives free pages back to the file system, a share at a time (`vacuum_database()`). The databases are made with
//! `auto_vacuum=INCREMENTAL`, so their files only shrink when asked.

use crate::conn::Conn;
use std::time::{Duration, Instant};

/// `DATABASE_VACUUM_FREQUENCY_SECONDS`
const SPACING: Duration = Duration::from_secs(60);
/// `DATABASE_FREE_PAGES_THRESHOLD_PC`: nothing is done until more than this share of the pages is free.
const THRESHOLD_PERCENT: i64 = 5;
/// `DATABASE_FREE_PAGES_VACUUM_PC`: the share of the free pages that one run returns.
const SHARE_PERCENT: i64 = 10;

/// When one database may be vacuumed again. Its writer keeps one and calls [`run`](Self::run) after its work,
/// outside a transaction.
#[derive(Debug, Default)]
pub struct Vacuum {
    next: Option<Instant>,
}

impl Vacuum {
    /// Does nothing when the last call that did something was less than a minute before `now`. `name` is for the log.
    pub fn run(&mut self, database: &Conn, name: &str, now: Instant) {
        if self.next.is_some_and(|next| next > now) {
            return;
        }
        self.next = Some(now + SPACING);

        let (Some(free), Some(total)) = (database.free_page_count(), database.page_count()) else {
            return;
        };
        if free <= total * THRESHOLD_PERCENT / 100 {
            return;
        }
        // 0, for less than 10 free pages, makes SQLite return all of them, as it does for C
        let pages = free * SHARE_PERCENT / 100;
        tracing::debug!("{name}: Freeing {pages} database pages");
        // execute_batch() logs what fails
        let _ = database.execute_batch(&format!("PRAGMA incremental_vacuum({pages})"));
    }
}
