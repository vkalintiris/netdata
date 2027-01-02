// SPDX-License-Identifier: GPL-3.0-or-later
//! The HTTP API of the crate, as its users see it: a request to a whole `Site`, and the answer. Where the answers of C were
//! recorded, ours are compared with them; where they are meant to differ is in `known_differences.rs`.

mod alerts;
mod allmetrics;
mod claim;
mod data;
mod describe;
mod functions;
mod known_differences;
mod promql;
mod registry;
mod site;
mod streaming;
mod support;
