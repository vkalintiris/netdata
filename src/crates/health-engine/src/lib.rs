// SPDX-License-Identifier: GPL-3.0-or-later
//! The alert engine of Netdata, without the Agent: it gives the same answers as the C engine in `src/health`.
//!
//! Text is bytes: alert files may hold any, and the identity of an alert is a hash over them.

#[cfg(any(test, feature = "fixtures"))]
pub mod check;
mod duration;
pub mod engine;
pub mod expression;
mod number;
pub mod pattern;
pub mod rule;
pub mod silencers;
mod text;
