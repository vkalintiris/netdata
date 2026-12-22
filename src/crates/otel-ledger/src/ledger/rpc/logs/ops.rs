//! The operations of the `otel-logs` Function (design 2): `rows`, `stats`,
//! `search`, `fields`, `suggest` and `record`, chosen by the request's
//! top-level `op`. The existing request (`super::handler`) is untouched:
//! `route` sends every body without `op` to it before anything is parsed.
//!
//! `search` is `rows` for the default list (newest first from the end of
//! the window, no anchor) with the sections of `stats`, both answered from
//! one reading of the files:
//!
//! - its request is the `rows` request without `direction` and `anchor`,
//!   plus `timeline` and `values` as `stats` takes them (at least one);
//! - its answer has the members of a `rows` answer and of a `stats` answer;
//!   `status.covered` is one part of whole seconds: every matching line of
//!   it is in `rows`, and the sections count exactly its records;
//! - a call that stops at its budget gives `status.next`, which the same
//!   request continues; a call whose list is full, or cut by `max_bytes`,
//!   gives `then` instead: `then.rows` is the `next` of a `rows` request of
//!   the same `query`, `then.stats` the `next` of a `stats` request of the
//!   same `query`, `timeline` and `values`. `search` never continues a full
//!   list, and it does not count the second its list stopped in;
//! - its lines and its statistics fit the link together: the lines get
//!   `max_bytes`, or less when the most the request's statistics can take
//!   leaves less (`wire::search_rows_bytes`); a request that leaves no room
//!   for a line is refused;
//! - nothing declares it: a plugin without it refuses `"op": "search"` as
//!   any unknown operation (`unknown_op`, at `/op`), before any work.
//!
//! - `route` — the choice between the two, on the raw body.
//! - `wire` — the requests, parsed and validated, and the answers.
//! - `admission` — the limit of calls in flight per operation.
//! - `fileset` — the file set of a call, from the registries.
//! - `handler` — the operations themselves, and the `status` of a call.
//! - `rows` — the answer of `rows` from the engine's page: the shared
//!   tables, the cuts and the byte budget.
//! - `stats` — the answer of `stats` from the engine's counts: buckets,
//!   values and the `uncounted` issues.

mod admission;
mod fileset;
mod handler;
mod pieces;
mod route;
mod rows;
mod stats;
mod wire;

pub(crate) use fileset::FileSets;
pub(crate) use handler::LogsOpsHandler;
pub(crate) use route::LogsFunction;

#[cfg(test)]
mod tests;
