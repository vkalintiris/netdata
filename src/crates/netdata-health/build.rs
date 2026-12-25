// SPDX-License-Identifier: GPL-3.0-or-later
//! Makes the header for the Agent's C code from `src/interface.rs`.

fn main() {
    c_header::Header {
        name: "netdata-health-engine", // `NETDATA_HEALTH_H` is the guard of the Agent's health.h
        source: "src/interface.rs",
        prefix: "netdata_health",
        includes: &[],
        known: &[],
    }
    .write();
}
