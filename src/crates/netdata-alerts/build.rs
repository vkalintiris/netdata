// SPDX-License-Identifier: GPL-3.0-or-later
//! Makes the header for the Agent's C code from `src/interface.rs`.

fn main() {
    c_header::Header {
        name: "netdata-alerts",
        source: "src/interface.rs",
        prefix: "netdata_alerts",
        includes: &["netdata-health-engine.h", "netdata-promql.h"],
        known: &[
            ("Bytes", "netdata_health_bytes_t"),
            ("SqlEnd", "netdata_health_sql_end_t"),
            ("TextVisitor", "netdata_health_text_visitor_t"),
            ("Settings", "netdata_promql_settings_t"),
        ],
    }
    .write();
}
