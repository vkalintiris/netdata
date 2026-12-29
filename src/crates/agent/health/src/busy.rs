// SPDX-License-Identifier: GPL-3.0-or-later
//! The metadata database can be locked by somebody else. A statement then takes seconds until it is refused, and there can be
//! thousands of them: after the first refusal the others are not tried for a while. Who needs their work done does it later.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};

use nd_sqlite::Conn;
use nd_sqlite::rusqlite::{self, ErrorCode};

use crate::clock::Clock;
use crate::sql::Refused;

const SECOND_US: u64 = 1_000_000;

/// After the first refusal. It doubles with each further one, up to `LONGEST_US`.
const FIRST_US: u64 = 5 * SECOND_US;
const LONGEST_US: u64 = 60 * SECOND_US;

/// So many refusals in a row, about two minutes, pass for a short time.
const SHORT: u32 = 5;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Access {
    Read,
    Write,
}

impl Access {
    pub(crate) fn of(sql: &str) -> Self {
        if sql.starts_with("SELECT") || sql.starts_with("WITH") {
            Self::Read
        } else {
            Self::Write
        }
    }
}

/// Nothing is tried until then, by the clock that never goes back.
#[derive(Default)]
struct Rest {
    until: AtomicU64,
    refusals: AtomicU32,
}

/// What the database refused lately because it was locked. Who writes usually does not hold up those who read.
pub(crate) struct Busy {
    clock: Arc<dyn Clock>,
    reads: Rest,
    writes: Rest,
    /// The daemon ends: after one more refusal nothing is tried.
    is_ending: AtomicBool,
}

impl Busy {
    pub(crate) fn new(clock: Arc<dyn Clock>) -> Self {
        Self {
            clock,
            reads: Rest::default(),
            writes: Rest::default(),
            is_ending: AtomicBool::new(false),
        }
    }

    fn of(&self, access: Access) -> &Rest {
        match access {
            Access::Read => &self.reads,
            Access::Write => &self.writes,
        }
    }

    fn rests(&self, access: Access) -> bool {
        let until = self.of(access).until.load(Ordering::Relaxed);
        until != 0 && self.clock.monotonic_us() < until
    }

    /// Whether the database is locked, and not for long yet: what can wait should.
    pub(crate) fn is_for_now(&self) -> bool {
        self.rests(Access::Write) && self.writes.refusals.load(Ordering::Relaxed) < SHORT
    }

    /// What was put off gets a last try.
    pub(crate) fn end(&self) {
        self.is_ending.store(true, Ordering::Relaxed);
        for rest in [&self.reads, &self.writes] {
            rest.until.store(0, Ordering::Relaxed);
        }
    }

    fn note_done(&self, access: Access) {
        let rest = self.of(access);
        if rest.refusals.load(Ordering::Relaxed) != 0 {
            rest.refusals.store(0, Ordering::Relaxed);
            rest.until.store(0, Ordering::Relaxed);
        }
    }

    fn note_refused(&self, access: Access) {
        if access == Access::Read {
            // then it takes nothing either
            self.note_refused(Access::Write);
        }
        let rest = self.of(access);
        let before = rest.refusals.fetch_add(1, Ordering::Relaxed);
        let pause = (FIRST_US << before.min(10)).min(LONGEST_US);
        let until = if self.is_ending.load(Ordering::Relaxed) {
            u64::MAX
        } else {
            self.clock.monotonic_us().saturating_add(pause)
        };
        rest.until.store(until, Ordering::Relaxed);
        if before == 0 {
            tracing::warn!(
                "HEALTH: the metadata database is locked. What it does not take is kept in memory, and tried again later."
            );
        }
    }
}

/// A connection whose statements are not tried while the database is taken for locked.
#[derive(Clone, Copy)]
pub(crate) struct Db<'a> {
    conn: &'a Conn,
    /// `None` if each statement is tried.
    busy: Option<&'a Busy>,
}

enum Failure {
    Database(rusqlite::Error),
    /// By a statement in it: this is noted already.
    Refused,
}

impl From<rusqlite::Error> for Failure {
    fn from(error: rusqlite::Error) -> Self {
        Self::Database(error)
    }
}

impl<'a> Db<'a> {
    pub(crate) fn new(conn: &'a Conn, busy: &'a Busy) -> Self {
        let busy = Some(busy);
        Self { conn, busy }
    }

    /// For who waits for the answer, whatever it takes.
    pub(crate) fn patient(conn: &'a Conn) -> Self {
        Self { conn, busy: None }
    }

    pub(crate) fn rests(self, access: Access) -> bool {
        self.busy.is_some_and(|busy| busy.rests(access))
    }

    /// Runs a statement, unless the database is taken for locked.
    pub(crate) fn with<T>(
        self,
        access: Access,
        work: impl FnOnce(&Conn) -> rusqlite::Result<T>,
    ) -> Result<T, Refused> {
        if self.rests(access) {
            return Err(Refused);
        }
        let done = work(self.conn).map_err(|error| self.refuse(access, error))?;
        if let Some(busy) = self.busy {
            busy.note_done(access);
        }
        Ok(done)
    }

    /// Runs `work`, which writes, in one transaction. It is undone if `work` fails.
    pub(crate) fn transaction<T>(
        self,
        work: impl FnOnce(Db<'_>) -> Result<T, Refused>,
    ) -> Result<T, Refused> {
        if self.rests(Access::Write) {
            return Err(Refused);
        }
        let busy = self.busy;
        let done = self
            .conn
            .transaction(|conn| work(Db { conn, busy }).map_err(|Refused| Failure::Refused));
        done.map_err(|failure| match failure {
            Failure::Database(error) => self.refuse(Access::Write, error),
            Failure::Refused => Refused,
        })
    }

    fn refuse(self, access: Access, error: rusqlite::Error) -> Refused {
        let is_locked = matches!(
            error.sqlite_error_code(),
            Some(ErrorCode::DatabaseBusy | ErrorCode::DatabaseLocked)
        );
        if let Some(busy) = self.busy.filter(|_| is_locked) {
            busy.note_refused(access);
        }
        Refused::from(error)
    }
}
