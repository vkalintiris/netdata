// SPDX-License-Identifier: GPL-3.0-or-later
//! The parts of the daemon, one module for each engine: what it needs, what it gives, when it starts and
//! stops.
//!
//! A module has a function `start`, which tells [`Parts`] how to stop the part. Where others need a part before it can start,
//! there is an `open` too, which returns it. [`crate::boot`] calls them, and has the order with its reasons. `open` gets the
//! engines that it needs, as there is no [`Agent`] yet; `start` gets that.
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
//! So hosts, hooks and engines own each other. Nothing cuts this circle: the hosts and all that the hooks lead to live until
//! the process exits, and their `Drop` never runs. What has to happen at the end, such as storing or telling a peer, must be
//! a stop that is given to [`Parts`]. Health and Cloud keep only a `Weak` of the hosts.
//!
//! # What is still connected later
//!
//! Some engines need each other without the hosts between them. Then one of the two is made first and gets the other
//! when that is there, in most cases as a `Weak`, and before the first host unless this list says otherwise:
//!
//! - `ForStreaming` of [`streaming`] gets the side that receives. The side that sends asks it, and is needed to make the other.
//! - `ForNodes` of [`cloud`] gets streaming, which asks for the claim. [`cloud::join`] takes what only this gives.
//! - The rotation of [`storage`] gets the contexts, which need the tiers. What was dropped before is no news: they have loaded
//!   nothing yet.
//! - The nodes of [`cloud`] get the connection, the contexts and health after the hosts were loaded, in [`cloud::join`]. What
//!   happens before leaves a mark and is told when Cloud is there.
//! - [`health`] gets the rules of `alerts.d` when [`alerts::open`] has made them, after the hosts and before
//!   [`health::start`], if alerts are on at all.
//! - The functions of the local host get that host when it is made: dynamic configuration needs them before.
//! - [`web::Front`] gets the endpoints last. Its sockets are open since before the change of user, and until then it answers
//!   503.
//!
//! [`Agent`]: crate::boot::Agent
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
