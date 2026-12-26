// SPDX-License-Identifier: GPL-3.0-or-later
//! Makes the header for the Agent's C code from `src/interface.rs`.

fn main() {
    c_header::Header {
        name: "netdata-alerts",
        source: "src/interface.rs",
        prefix: "netdata_alerts",
        includes: &["netdata-promql.h"],
        known: &[("Settings", "netdata_promql_settings_t")],
    }
    .write();
}
