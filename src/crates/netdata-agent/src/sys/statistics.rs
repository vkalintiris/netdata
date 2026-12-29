// SPDX-License-Identifier: GPL-3.0-or-later
//! What the Agent counts about itself, for its own charts: `src/daemon/pulse/pulse-rust.c`.

/// What was done with SQLite.
#[repr(C)]
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct SqlCounts {
    /// The statements that worked.
    pub ok: u64,
    /// Those that did not.
    pub failed: u64,
    /// Those of `failed` that waited too long for another program.
    pub busy: u64,
    /// Those of `failed` that waited too long for another statement of the same connection.
    pub locked: u64,
    /// The rows of all answers.
    pub rows: u64,
}

unsafe extern "C" {
    /// Adds to the charts `netdata.sqlite3_*`. The caller may hold any lock. A build with internal checks stops the Agent if the
    /// calling thread is one of those that MUST NOT use a database, because others wait for them.
    pub fn nd_agent_count_sql(counts: *const SqlCounts);
}
