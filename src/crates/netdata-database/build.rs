// SPDX-License-Identifier: GPL-3.0-or-later
//! Makes the header for the Agent's C code from `src/interface.rs`.
use std::env;

fn main() {
    // The linkers take two copies of SQLite without a word.
    let has_own_copy = env::var_os("CARGO_FEATURE_BUNDLED").is_some();
    if has_own_copy && env::var_os(c_header::DIRECTORY).is_some() {
        panic!("the feature `bundled` is for tests: a build of the Agent must not turn it on");
    }
    c_header::Header {
        name: "netdata-database",
        source: "src/interface.rs",
        prefix: "netdata_database",
        includes: &["netdata-agent.h"],
        known: &[("Bytes", "nd_agent_bytes_t")],
    }
    .write();
}
