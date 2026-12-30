// SPDX-License-Identifier: GPL-3.0-or-later
//! The parts of the daemon, one module for each engine: what it needs, what it gives, when it starts and
//! stops.
//!
//! A module has a function `start(parts, ...)`, which gets what the part needs, tells [`Parts`] how to stop it, and returns
//! what others need of it. Where others need a part before it can start, there is an `open` too. [`crate::daemon::run`]
//! calls them.
//!
//! # The order of the start
//!
//! Each part needs only those above it.
//!
//! 1. [`storage`]: dbengine or memory. Recovery takes long and needs nobody.
//! 2. [`metadata`]: databases and their writer. Archived hosts and charts are read from them.
//!    [`model::hosts`]: the model without a host, which the parts below keep.
//! 3. [`functions`]: the calls, and dynamic configuration. [`registry`]. [`cloud`], which hears of all that follows.
//! 4. [`health`] and [`ml`]: only their state, so that hosts and charts can have it.
//! 5. [`streaming`]: the side that sends. [`contexts`], empty. Then the side that receives, which refuses children for now.
//! 6. [`model`]: its hooks are connected with all of the above, so that no host is ever without them. The local host is
//!    created here, with its labels from the system information; then the archived hosts are loaded.
//! 7. [`health`]: the rules, and the thread that evaluates them; then the same for [`alerts`]. [`cloud`]: the claim.
//! 8. [`streaming`] again: from now on children are welcome.
//! 9. [`web`]: the endpoints, and the children, which wait at the port. It was open since before the change of user.
//! 10. [`statsd`], [`collectors`], [`profile`], the threads of [`ml`], [`exporting`], the connection of [`cloud`].
//! 11. [`pulse`]: charts of the daemon about the others.
//!
//! # The order of the stop
//!
//! It is the order of [`Step`], from the side that brings work to the side that stores it: the web server and health, then
//! collectors and streaming, machine learning, contexts, Cloud, dbengine, the metadata, the databases. A part submits its
//! last writes before the part that stores them stops. The time limits are in [`Step::limit`].
//!
//! # The circle
//!
//! The model tells contexts, machine learning, health, streaming and Cloud what happens, and all of these hold hosts and
//! charts of the model. The daemon has one value that implements `nd_model::Hooks` and has an `Arc` of each of them. So the
//! model is made first, without hooks and without a host (`Hosts::unconnected`), and each engine gets it when it is made.
//! [`model::open`] gives it the hooks (`Hosts::connect`) before the first host: until then the model refuses to make one.
//! See [`model`] for the hooks.
//!
//! So hosts, hooks and engines own each other, and streaming and machine learning do too. Nothing cuts this circle: the
//! values live until the process exits, and their `Drop` never runs. What has to happen at the end, such as storing or
//! telling a peer, must be a stop that is given to [`Parts`].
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
pub mod registry;
pub mod statsd;
pub mod storage;
pub mod streaming;
pub mod web;
