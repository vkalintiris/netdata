// SPDX-License-Identifier: GPL-3.0-or-later
//! The parts of the daemon, one module for each engine: what it needs, what it gives, when it starts and stops, and what is
//! still to be joined.
//!
//! A module that is joined has a function `start(parts, ...)`, which gets what the part needs, tells [`Parts`] how to stop
//! it, and returns what others need of it. [`crate::daemon::run`] calls them. A module with documentation only is the plan
//! for an engine that is not joined yet; joining it means to write that function there, and one call in `run`.
//!
//! # The order of the start
//!
//! Each part needs only those above it.
//!
//! 1. [`storage`]: dbengine or memory. Recovery takes long and needs nobody.
//! 2. [`metadata`]: databases and their writer. Archived hosts and charts are read from them.
//! 3. [`functions`]: the calls, and dynamic configuration. [`registry`]. [`cloud`], which hears of all that follows.
//! 4. [`health`] and [`ml`]: only their state, so that hosts and charts can have it; and [`contexts`], empty.
//! 5. [`streaming`]: the sender, which the hooks of the model need.
//! 6. [`model`]: the hosts, with the hooks that lead to all others. The local host is created here, with its labels from the
//!    system information; then the archived hosts are loaded.
//! 7. [`health`]: the rules, and the thread that evaluates them; then the same for [`alerts`]. [`cloud`]: the claim.
//!    [`queries`].
//! 8. [`web`]: the endpoints. The port was open since before the change of user.
//! 9. [`streaming`] again: from now on children are welcome. They come through the web server.
//! 10. [`statsd`], [`collectors`], the threads of [`ml`], [`exporting`], the connection of [`cloud`].
//! 11. [`pulse`]: charts of the daemon about the others.
//!
//! # The order of the stop
//!
//! It is the order of [`Step`], from the side that brings work to the side that stores it: the web server and health, then
//! collectors and streaming, machine learning, contexts, Cloud, dbengine, the metadata, the databases. A part submits its
//! last writes before the part that stores them stops. The time limits are in [`Step::limit`].
//!
//! # The circle, and how it is cut
//!
//! The model tells contexts, machine learning, health, streaming and metadata what happens, and all of these hold hosts and
//! charts of the model. The daemon has one value that implements `nd_model::Hooks` and has an `Arc` of each of them; so they
//! are made before the model, without it. What they need of the model later, such as "give me the host with this identity",
//! they get as a closure or trait over an `OnceLock<Arc<nd_model::Hosts>>` that [`model`] fills. See there for the hooks.
//!
//! [`Parts`]: crate::frame::Parts
//! [`Step`]: crate::shutdown::Step
//! [`Step::limit`]: crate::shutdown::Step::limit

pub mod alerts;
pub mod cloud;
pub mod collectors;
pub mod contexts;
pub mod exporting;
pub mod functions;
pub mod health;
pub mod metadata;
pub mod ml;
pub mod model;
pub mod profile;
pub mod pulse;
pub mod queries;
pub mod registry;
pub mod statsd;
pub mod storage;
pub mod streaming;
pub mod web;
