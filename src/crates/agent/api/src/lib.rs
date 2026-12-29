// SPDX-License-Identifier: GPL-3.0-or-later
//! The HTTP API: endpoints, their parameters, access and answers.
//!
//! A request goes from the web server or from Cloud to a [`Site`], which finds the node (`/host/X`, `/node/X`) and
//! gives the rest of the path to its [`Router`]. The router finds the [`Endpoint`] in [`ROUTES`], checks the access,
//! calls the [`Handler`], and makes an answer of the [`Reply`] or the [`ApiError`]. Nothing else does any of this.
//!
//! # Adding an endpoint
//!
//! 1. The path, its access rule and the [`Endpoint`] are in `table.rs` already. Several paths can share an endpoint;
//!    [`Caller::version`] tells the versions apart. Only a new path needs a change there.
//! 2. Make `src/endpoints/<name>.rs` with a struct that holds what the endpoint needs, and add it to
//!    `src/endpoints/mod.rs`. No globals: the daemon gives everything when it builds the router with [`Router::on`].
//! 3. For what the crate cannot depend on, define a small trait next to the endpoint, in the words of the endpoint. The
//!    daemon implements it. Look at `endpoints/stream_info.rs`.
//! 4. Implement [`Operation`]: `parse` makes a typed request from the [`Params`], `run` answers it. MCP and other code
//!    in the daemon call `run` with a request that they made, after [`authorize`]. Implement [`Handler`] directly only
//!    if the endpoint needs the HTTP request itself.
//!
//! ```
//! use nd_api::{ApiError, Call, Caller, Operation, Reply};
//!
//! struct Uptime(std::time::Instant);
//!
//! impl Operation for Uptime {
//!     type Request = bool;
//!
//!     fn parse(&self, call: &Call<'_>) -> Result<bool, ApiError> {
//!         Ok(call.params.get("unit") == Some("ms"))
//!     }
//!
//!     fn run(&self, _: &Caller<'_>, ms: &bool) -> Result<Reply, ApiError> {
//!         let up = self.0.elapsed();
//!         let up = if *ms { up.as_millis() } else { up.as_secs().into() };
//!         Ok(Reply::json(up.to_string()))
//!     }
//! }
//! ```
//!
//! # Rules
//!
//! - Handlers run on threads that may block. Work that takes long calls [`Control::check`] now and then: it fails when
//!   the deadline passed or the client is gone. [`Control::with_timeout_ms`] adds the `timeout` of a request.
//! - Report the progress of long work to [`Transactions`], under [`Caller::transaction`].
//! - The parameters are decoded: do not decode again. All of them come from anybody, so bound what they can allocate,
//!   and never make a path of one. Names (`options`, `format`, ...) are in [`names`], the time window is [`TimeWindow`].
//! - A [`Reply`] is not cacheable unless you say so. Use [`Reply::untrusted`] for a body that others made.
//! - Text answers are for errors ([`ApiError::bad_request`]); keep the words of C, scripts look for them.
//! - The rows and wrappers of data queries are in [`data`]: make a [`data::Answer`] and call [`data::write`].
//! - What a request asks about is found through [`selection::QueryData::select`]: data, weights and badges use it, and
//!   so does whatever else queries metrics, so that all of them select the same way.
//!
//! # Tests
//!
//! Test an endpoint with a `Request::default()` whose fields you set, as `tests/site.rs` does. Then compare it with a C
//! daemon: serve it in `examples/serve.rs`, and give the same requests to `examples/compare.rs`.

pub mod access;
mod bearer;
mod call;
mod cloud;
pub mod data;
pub mod endpoints;
mod error;
mod files;
mod host;
mod limits;
#[cfg(test)]
mod metric_tests;
pub mod names;
mod params;
mod reply;
mod router;
pub mod selection;
mod table;
#[cfg(test)]
mod testing;
mod transactions;

pub use bearer::{BearerTokens, Issued};
pub use call::{Call, Caller, Control, Handler, Operation};
pub use cloud::Cloud;
pub use error::ApiError;
pub use host::{Host, Hosts};
pub use params::{Params, TimeWindow};
pub use reply::Reply;
pub use router::{Mcp, Router, Site, authorize};
pub use table::{Endpoint, ROUTES, Route, Rule, find, of};
pub use transactions::{Finished, Transaction, Transactions};
