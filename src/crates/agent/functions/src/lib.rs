// SPDX-License-Identifier: GPL-3.0-or-later
//! Functions: their registry, permissions, and calls that can be cancelled and time out.
//!
//! A Function is a named operation that a plugin, a child or the daemon offers.
//!
//! - [`Functions`] is the service: it holds the calls in progress and makes the [`HostFunctions`] of each host.
//! - A [`Provider`] runs the calls of the functions it registered. [`Remote`] is the provider for a plugin or a
//!   child, [`local`] makes one from a function of the daemon.
//! - [`Functions::call`] is one future per call, so a call ends exactly once. It ends with the [`Reply`] of the
//!   provider, or with the reason why there is none.
//!
//! Calls need a Tokio runtime. A plugin or a child needs one [`Remote`] for each connection, and its [`Link`] must
//! not block. [`Limits`] bounds the calls, the functions of a host and the sizes.

#![forbid(unsafe_code)]

mod access;
mod call;
mod catalog;
mod payload;
mod provider;
mod registry;
mod remote;
mod reply;
mod sync;

pub use access::{access_from_name, access_names};
pub use call::{Caller, Functions, Limits, Request, gone_when, parse_transaction};
pub use catalog::{FunctionsAcrossHosts, ManifestFunction};
pub use nd_plugin_proto::command::{Access, ResultFormat};
pub use payload::validate_payload;
pub use provider::{Invocation, Provider, Responder, local};
pub use registry::{
    Definition, Function, HostFunctions, HostHooks, Origin, Remover, is_dyncfg_command,
};
pub use remote::{Link, Remote};
pub use reply::{Reply, status};
pub use uuid::Uuid;
