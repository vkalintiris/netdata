// SPDX-License-Identifier: GPL-3.0-or-later
//! The one Rust library that the Netdata Agent links.
//!
//! A static library of Rust contains the standard library, so a program can link only one. Each crate that the Agent's C
//! code calls is a dependency here. It exports its functions itself, and its build script makes its C header.

// Each of these crates catches a panic before it returns to C.
#[cfg(panic = "abort")]
compile_error!("The Agent's Rust library requires panic=unwind, so that a panic does not reach C");

// The name brings each crate, with its exported functions, into the library.
use netdata_health as _;
use netdata_promql as _;
