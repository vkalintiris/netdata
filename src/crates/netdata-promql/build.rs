// SPDX-License-Identifier: GPL-3.0-or-later
//! Makes the header for the Agent's C code from `src/interface.rs`.

fn main() {
    c_header::Header {
        name: "netdata-promql",
        source: "src/interface.rs",
        prefix: "netdata_promql",
        includes: &["netdata-agent.h"],
        known: &[("Bytes", "nd_agent_bytes_t"), ("Poll", "nd_agent_poll_t")],
    }
    .write();
}
