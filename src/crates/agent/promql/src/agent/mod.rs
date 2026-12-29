// SPDX-License-Identifier: GPL-3.0-or-later
// From netdata-promql/src/agent/mod.rs at 5e09cda807.
//! The daemon's data as a data source of the PromQL engine, over the traits of `catalogue` and `storage`. Nothing here
//! knows the HTTP API.
mod describe;
mod errors;
pub(crate) mod labels;
pub(crate) mod matching;
pub(crate) mod selection;
pub(crate) mod series;
pub(crate) mod store;
pub(crate) mod usage;

pub use store::Data;
pub(crate) use store::{Description, Reading, Store};
