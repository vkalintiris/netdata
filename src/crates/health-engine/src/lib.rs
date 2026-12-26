// SPDX-License-Identifier: GPL-3.0-or-later
//! The alert engine of Netdata, without the Agent. It replaced one in C, and gives the same answers.
//!
//! Text is bytes: alert files may hold any, and the identity of an alert is a hash over them.
//!
//! With the feature `fixtures` there is also what only the tests use: reading alert files, which the Agent still does in C, and
//! the comparison with a trace of the engine, in Rust or in C.

#[cfg(any(test, feature = "fixtures"))]
pub mod check;
#[cfg(any(test, feature = "fixtures"))]
pub mod definition;
pub mod engine;
pub mod expression;
mod number;
pub mod pattern;
pub mod rule;
pub mod silencers;
mod text;
