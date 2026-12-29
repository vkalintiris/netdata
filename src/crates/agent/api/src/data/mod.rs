// SPDX-License-Identifier: GPL-3.0-or-later
//! Data queries: the typed request, and the answer in every format from the result of the engine.
//!
//! [`result`] is the input of the writers. It has the names and fields of `nd-query`, so that it can become
//! `pub use nd_query::{..}` when that crate is ready.

pub(crate) mod answer;
mod json2;
mod request;
pub mod result;
mod rows;
mod summary;
#[cfg(test)]
mod tests;
mod text;
mod wrap1;
mod wrap2;

pub use answer::{Answer, MetricInfo, Timings, Versions, write};
pub use request::{DataRequest, JsonP, Scope};
pub use result::Options;
