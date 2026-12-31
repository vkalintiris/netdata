# Rules for the crate `netdata-database`

Follow the root [AGENTS.md](../../../AGENTS.md) and [src/crates/AGENTS.md](../AGENTS.md).

This crate has the databases of the Agent, and all of its SQL. Which files there are is in [src/lib.rs](src/lib.rs).

## The border

- Only this crate names `rusqlite`. No connection, row or SQL text leaves it: a function says what is stored, such as "this
  alert". So nobody can write outside of a transaction, or forget how old files have to be read.
- C has no SQL, and does not call SQLite. Rust calls the modules, and C calls `interface.rs`. The build makes the C header from it: never write or edit the header.
- What the crate needs of the Agent, as the log and the charts about SQLite, comes from `netdata-agent` through `told.rs`. The
  tests have a listener there, so they need no Agent.
- SQLite itself is the exception to the rule that `netdata-agent` declares all functions of C: `rusqlite` calls it. Its
  extension `recover` is not in `rusqlite`, so `meta/repair.rs` declares its functions.

## One copy of SQLite

- The Agent links the SQLite that CMake has. The feature `bundled` brings another one, for `cargo test`. It MUST be used in
  `[dev-dependencies]` only: two copies in one process damage the files. `build.rs` stops a build of the Agent that has it.
- You MUST NOT turn on `modern_sqlite` or `buildtime_bindgen` of `rusqlite`: the Agent has to link with an SQLite of the system
  too, whose lowest version is in `packaging/cmake/Modules/NetdataSQLite.cmake`.

## Files, connections, statements

- `connection.rs` is the only place that opens a file. Each connection has one thread at a time.
- A file that stays open and has more than one thread is a `Database`. Its writers take turns, and each read has a connection of
  its own, but only with a WAL.
- Who writes a file has the turn of `turns.rs` for the whole transaction: `Database` takes it, and who writes much lets the
  others go first. A thread that has it MUST NOT ask for it again: that fails.
- When the Agent ends, `Database::close` waits some seconds for the threads that still use the file. If one needs longer, the
  file stays open and the next start replays its log. So nothing is freed that a thread still uses. The closing itself is done by a
  thread that is left alone when the disk needs longer than the caller has time.
- What the end of the Agent still stores has only some time, and on a slow disk a checkpoint takes long and cannot be interrupted. So
  it MUST NOT copy a log or give free pages back: `Meta::keep_log`, `Models::store_only`, `Contexts::flush_last`. A `Scan` commits in parts then, so that its
  end is short. When no time is left, C does not close the files at all (`databases_leave_open`).
- Rows go one by one to a closure of the caller. It MUST NOT write to the same database, which would wait for itself.
- All that belongs together is one `Writer::write`. A change in memory MUST wait until it has returned `Ok`.
- The one transaction that lasts over several calls of C is a `Scan`, the charts of a node. Its thread has the turn until the end of
  the scan: whatever C does between the calls MUST NOT write the file. Only the end says whether the rows are stored.
- `cleanup.rs` deletes what the user cannot get back. What cannot be read there, or what the Agent cannot tell, MUST mean that
  nothing is deleted and that it is tried again. So the question is a part of the `DELETE`, or it is asked in its transaction.
- Statements run through `Work` only: it logs, counts, and reads a statement that writes to its end. `query_row` of `rusqlite`
  can hide that an `INSERT ... RETURNING` failed.
- A connection has `SQLITE_DBCONFIG_ENABLE_QPSG`: a kept statement has one plan for all values. The text of a statement MUST NOT
  depend on a value for its plan to be good.

## Reading

- Files are years old, and each version of the Agent wrote its own types into them. Read a column with `loose.rs`, not with
  `row.get`, which ends the whole answer at the first value of another type.
- The tests of the Agent write and read rows with `meta::probe`, which only builds with the feature `agent-tests` have.
- Texts that came from collectors are bytes. They MUST NOT pass through `loose::text`, which replaces what is not UTF-8:
  `loose::bytes` reads them. They are bound as `ValueRef::Text`; as a blob, no `WHERE` of an older Agent finds them.

## The tables of `netdata-meta.db`

- `meta/tables.rs` has them, for a new file. A change of an existing table also needs a step in `meta/opening.rs` and a higher
  `VERSION`; each step is one transaction together with its version.
- A file from before Netdata 2.0 is refused, and not a byte of it or its log changes: the user can go back and take the way
  over a 2.x version. Nothing that writes, a `PRAGMA` neither, MUST run before its version is known.
- A damaged file is repaired by the next start of the Agent (`meta/repair.rs`), with an extension that only the bundled SQLite
  has: the feature `recover`, which CMake turns on.

## To add a database

1. A module with its tables and a type for the file, as `alerts.rs`. Comments of the functions say what is stored and who waits.
2. Tests beside it, on real files: what is written and read after a restart, a file that is damaged, a file that another
   program holds, and what an older Agent wrote.
3. Delete the C code that did it before.

## Commands

Run these from `src/crates`:

- Tests: `cargo test --locked -p netdata-database`. They need no Agent.
- Lints: `cargo clippy --locked -p netdata-database --all-targets`.
