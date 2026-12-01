//! The operations of the `otel-logs` Function (design 2): `rows`, `stats`,
//! `fields`, `suggest` and `record`, chosen by the request's top-level
//! `op`. The existing request (`super::handler`) is untouched: `route`
//! sends every body without `op` to it before anything is parsed.
//!
//! - `route` — the choice between the two, on the raw body.
//! - `wire` — the requests, parsed and validated, and the answers.
//! - `admission` — the limit of calls in flight per operation.
//! - `fileset` — the file set of a call, from the registries.
//! - `handler` — the operations themselves, and the `status` of a call.

mod admission;
mod fileset;
mod handler;
mod route;
mod wire;

pub(crate) use fileset::FileSets;
pub(crate) use handler::LogsOpsHandler;
pub(crate) use route::LogsFunction;

#[cfg(test)]
mod tests;
