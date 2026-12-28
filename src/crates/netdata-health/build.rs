// SPDX-License-Identifier: GPL-3.0-or-later
//! Makes the header for the Agent's C code from `src/interface.rs`.

fn main() {
    c_header::Header {
        name: "netdata-health-engine", // `NETDATA_HEALTH_H` is the guard of the Agent's health.h
        source: "src/interface.rs",
        prefix: "netdata_health",
        includes: &["netdata-agent.h"],
        known: &[
            ("Bytes", "nd_agent_bytes_t"),
            ("RRDHOST", "RRDHOST"),
            ("RRDSET", "RRDSET"),
            ("RRDSET_ACQUIRED", "RRDSET_ACQUIRED"),
            ("Reading", "nd_agent_reading_t"),
            ("Poll", "nd_agent_poll_t"),
        ],
    }
    .write();
}
