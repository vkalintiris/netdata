// SPDX-License-Identifier: GPL-3.0-or-later
//! Hosts, charts, storage and contexts, for the tests of what reads them.
//!
//! - [`stored`], [`tiers`]: metrics with samples that the test writes down, for what only reads. [`points`], [`values`]: what
//!   any metric has.
//! - [`host_spec`], [`localhost`]: a host of the model that keeps its samples in memory.
//! - [`World`]: hosts and the contexts of their charts, wired as in the daemon; also from a recorded description.
//! - [`differences`], [`Cases`]: our answers beside those recorded from the C daemon.
//!
//! The unit tests of `nd-base`, `nd-storage`, `nd-memdb`, `nd-model` and `nd-contexts` can use only what does not show a type
//! of their own crate: this crate has another copy of it.

mod answers;
mod hosts;
mod storage;
mod world;

pub use answers::{Cases, close, differences};
pub use hosts::{LOCAL, clock, host_spec, localhost, memory};
pub use storage::{Measured, point, points, stored, tiers, values};
pub use world::{Contexts, World};

#[cfg(test)]
mod tests;
