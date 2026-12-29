// SPDX-License-Identifier: GPL-3.0-or-later
//! Data queries: the typed request, and the answer in every format from the result of the engine.
//!
//! [`result`] is the input of the writers: the types of `nd-query`.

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

pub use answer::{AlertInfo, Answer, MetricInfo, Timings, Versions, write};
pub use request::{DataRequest, JsonP, Scope};
pub use result::{AnswerOptions, Options};
pub(crate) use wrap2::{agents_member, options_member, versions_member, writer};
