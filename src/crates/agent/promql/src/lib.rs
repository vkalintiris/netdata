// SPDX-License-Identifier: GPL-3.0-or-later
//! PromQL: its HTTP API, and the stored metrics as Prometheus series.
//!
//! - [`Api`] answers a request of the Prometheus HTTP API.
//! - [`Data`] is the data source of the engine for other users of it, such as the alert rules.
//! - [`catalogue`] and [`storage`] have the traits that the daemon has to implement for both.
//!
//! # Use
//!
//! - [`Api::handle`] blocks: call it on a thread that may block.
//! - A caller that gives requests a `gone` check also calls `Operations::tick` once a second.
//! - Call `Operations::shutdown` ([`Api::operations`]) before the storage engine closes.
//! - A panic in a request becomes status 500 only when the build unwinds panics.
//!
//! # Origin of the code
//!
//! Most files come from the branch `sjr-health` at revision `5e09cda807`, directory `src/crates`. They keep their names,
//! so that later changes of the branch can be merged. Each file says what it comes from.
//!
//! What a comment names of the branch may not be in this tree: its crates `netdata-agent` and `netdata-promql`, and C
//! sources under `src/`. Read them at that revision, for example with `git show 5e09cda807:<path>`.
//!
//! | Here | On the branch |
//! |---|---|
//! | `http/` | `netdata-promql/src/http/` |
//! | `agent/` | `netdata-promql/src/agent/` |
//! | `storage/{cursor,series,raw}.rs`, `storage/tests.rs` | `netdata-agent/src/storage/` |
//! | `storage/pages.rs` | `netdata-agent/src/{sys/storage.rs,storage/error.rs}` |
//! | `catalogue.rs` | the parts of `netdata-agent/src/{hosts,contexts,labels,text}.rs` that PromQL uses |
//! | `stop.rs` | `netdata-agent/src/stop.rs` |
//! | `fake/` | `netdata-agent/src/fake/` |
//! | `tests/` | `netdata-promql/src/tests/` |
//! | `fixtures.rs`, `bin/protocol_fixture.rs` | the same in `netdata-promql/src/` |
//! | `api.rs`, `settings.rs` | `netdata-promql/src/{entry,interface}.rs`, `src/web/api/promql/*.c` |
//!
//! The crate derives in parts from Prometheus and Go: see `NOTICE`.

#![cfg_attr(not(test), forbid(unsafe_code))]

mod agent;
mod api;
pub mod catalogue;
#[cfg(any(test, feature = "fake"))]
pub mod fake;
#[cfg(feature = "fixtures")]
pub mod fixtures;
// An error happens once in a request, so its size does not matter.
#[allow(clippy::result_large_err)]
mod http;
mod settings;
pub mod stop;
pub mod storage;
#[cfg(test)]
mod tests;

pub use agent::Data;
pub use api::{Api, Endpoint, Gone, Method, Operation, Operations, ROUTES, Request, Response};
pub use settings::Settings;
