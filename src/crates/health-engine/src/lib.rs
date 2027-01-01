// SPDX-License-Identifier: GPL-3.0-or-later
//! The alert engine of Netdata, without the Agent. It replaced one in C, and gives the same answers.
//!
//! Text is bytes: alert files may hold any, and the identity of an alert is a hash over them.
//!
//! With the feature `fixtures` there is also what only the tests use: the comparison with a trace of the engine, in Rust or in C.

pub mod answers;
#[cfg(any(test, feature = "fixtures"))]
pub mod check;
pub mod cloud;
pub mod configuration;
pub mod definition;
pub mod engine;
pub mod exec;
pub mod expression;
pub mod files;
mod json;
pub mod log;
pub mod message;
mod number;
pub mod pattern;
pub mod rule;
pub mod silencers;
mod text;
pub mod time;

/// JSON as json-c reads it, for the scenarios.
#[cfg(feature = "fixtures")]
pub use json::Value;
