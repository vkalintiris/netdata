// SPDX-License-Identifier: GPL-3.0-or-later
//! The one Rust library that the Netdata Agent links.
//!
//! A static library of Rust contains the standard library, so a program can link only one. Each crate that the Agent's C
//! code calls is a dependency here. It exports its functions itself, and its build script makes its C header.

// A panic never reaches C. That of a PromQL query ends only the query, that of the alert rules stops the rules, and that of
// the engine of today's alerts stops the Agent.
#[cfg(panic = "abort")]
compile_error!(
    "The Agent's Rust library requires panic=unwind, so that the panic of a query ends only the query"
);

// The name brings each crate, with its exported functions, into the library.
#[cfg(feature = "promql")]
use netdata_alerts as _;
use netdata_database as _;
use netdata_health as _;
#[cfg(feature = "promql")]
use netdata_promql as _;
