// SPDX-License-Identifier: GPL-3.0-or-later
//! The Function `dns-queries`: the last queries that this host sent, and how they were answered.

use nd_plugin::{Answer, function_table::charts};
use nd_text::fields::{Field, FieldFilter, FieldOptions, FieldSummary, FieldTransform, FieldType};

use crate::{
    cell::Cell,
    ebpf::dns::DnsQuery,
    limits::{Limits, Stop},
    table::{self, Column, DESCENDING, HIDDEN, TEXT, VISIBLE},
};

pub const NAME: &str = "dns-queries";
pub const HELP: &str = "Linux eBPF DNS query and response statistics (UDP/TCP, IPv4/IPv6)";

/// As long as the eBPF plugin keeps a query, so that each of them is in one answer when the answers follow each other.
const EVERY: u32 = 20;

pub fn answer(queries: Option<Vec<DnsQuery>>, limits: &Limits<'_>) -> Answer {
    match queries {
        Some(queries) => match table(queries, limits) {
            Ok(table) => Answer::json(table, EVERY.into()),
            Err(stop) => stop.answer("There are too many DNS queries for a table of them."),
        },
        None => Answer::error(
            503,
            "dns-queries: data not yet available (enable dns = yes in ebpf.d.conf)",
        ),
    }
}

fn table(queries: Vec<DnsQuery>, limits: &Limits<'_>) -> Result<Vec<u8>, Stop> {
    let mut json = table::begin(EVERY, HELP);
    table::rows(&mut json, columns(), queries.into_iter(), limits)?;
    json.member_add_string("default_sort_column", "Latency");
    charts(
        &mut json,
        &[("Traffic", &["Queries", "Responses"])],
        &[("Traffic", "Transport")],
    );
    let groups = [
        ("Transport", "Transport"),
        ("IPFamily", "IP Family"),
        ("Status", "Status"),
    ];
    table::group_by(&mut json, &groups);
    json.member_add_uint64("expires", crate::functions::now() + u64::from(EVERY));
    Ok(json.finalize())
}

/// The name of a number, or else the number.
fn named(names: &[(u16, &str)], number: u16) -> String {
    let known = names.iter().find(|(known, _)| *known == number);
    known.map_or_else(|| number.to_string(), |(_, name)| (*name).to_owned())
}

const QUERY_TYPES: [(u16, &str); 11] = [
    (1, "A"),
    (2, "NS"),
    (5, "CNAME"),
    (6, "SOA"),
    (12, "PTR"),
    (15, "MX"),
    (16, "TXT"),
    (28, "AAAA"),
    (33, "SRV"),
    (65, "HTTPS"),
    (255, "ANY"),
];

const RESPONSE_CODES: [(u16, &str); 10] = [
    (0, "NOERROR"),
    (1, "FORMERR"),
    (2, "SERVFAIL"),
    (3, "NXDOMAIN"),
    (4, "NOTIMP"),
    (5, "REFUSED"),
    (6, "YXDOMAIN"),
    (7, "YXRRSET"),
    (8, "NXRRSET"),
    (9, "NOTAUTH"),
];

const KEY: FieldOptions = FieldOptions {
    unique_key: true,
    ..VISIBLE
};

const fn text(key: &'static str, name: &'static str, options: FieldOptions) -> Field<'static> {
    Field {
        key,
        name,
        options,
        ..TEXT
    }
}

const fn count(key: &'static str, name: &'static str, units: &'static str) -> Field<'static> {
    Field {
        key,
        name,
        kind: FieldType::Integer,
        transform: FieldTransform::Number,
        units: Some(units),
        sort: DESCENDING,
        summary: FieldSummary::Sum,
        filter: FieldFilter::Range,
        options: HIDDEN,
        ..TEXT
    }
}

fn columns() -> Vec<Column<DnsQuery>> {
    let sticky = FieldOptions {
        sticky: true,
        ..KEY
    };
    let domain = Field {
        filter: FieldFilter::Facet,
        ..text("Domain", "Queried Domain Name", sticky)
    };
    let latency = Field {
        kind: FieldType::Duration,
        transform: FieldTransform::DurationSeconds,
        sort: DESCENDING,
        summary: FieldSummary::Max,
        filter: FieldFilter::Range,
        ..text("Latency", "Query-to-Response Latency", VISIBLE)
    };
    vec![
        Column::new(domain, |query| match query.domain.as_str() {
            "" => Cell::text("(unknown)"),
            domain => Cell::text(domain),
        }),
        Column::new(text("QueryType", "DNS Query Type", KEY), |query| {
            Cell::text(named(&QUERY_TYPES, query.query_type))
        }),
        Column::new(text("Transport", "Transport Protocol", KEY), |query| {
            Cell::text(if query.over_udp { "UDP" } else { "TCP" })
        }),
        Column::new(text("IPFamily", "IP Protocol Family", KEY), |query| {
            let is_ipv4 = query.server.is_ipv4();
            Cell::text(if is_ipv4 { "IPv4" } else { "IPv6" })
        }),
        Column::new(text("ServerIP", "DNS Server IP Address", KEY), |query| {
            Cell::text(query.server.to_string())
        }),
        Column::new(latency, |query| {
            Cell::Decimal(query.latency_us as f64 / 1e6)
        }),
        Column::new(
            text("Status", "Query Completion Status", VISIBLE),
            |query| Cell::text(if query.timed_out { "Timeout" } else { "OK" }),
        ),
        Column::new(text("RCode", "DNS Response Code", VISIBLE), |query| {
            Cell::text(named(&RESPONSE_CODES, query.response_code))
        }),
        // these two are for the chart
        Column::new(count("Queries", "DNS Queries (count)", "queries"), |_| {
            Cell::Number(1)
        }),
        Column::new(
            count("Responses", "DNS Responses (count)", "responses"),
            |query| Cell::Number((!query.timed_out).into()),
        ),
    ]
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::*;
    use crate::schema;

    #[test]
    fn queries_are_rows() {
        let query = DnsQuery {
            domain: "example.com".into(),
            query_type: 28,
            over_udp: true,
            server: [192, 0, 2, 53].into(),
            latency_us: 1_500_000,
            timed_out: false,
            response_code: 0,
        };
        let lost = DnsQuery {
            domain: String::new(),
            query_type: 99,
            over_udp: false,
            server: std::net::Ipv6Addr::LOCALHOST.into(),
            latency_us: 0,
            timed_out: true,
            response_code: 23,
        };
        let answer = answer(Some(vec![query, lost]), &Limits::new(None));
        assert_eq!(answer.status, 200);
        let table: Value = serde_json::from_slice(&answer.body).unwrap();
        schema::table().check(&table);
        assert_eq!(
            table["data"],
            json!([
                [
                    "example.com",
                    "AAAA",
                    "UDP",
                    "IPv4",
                    "192.0.2.53",
                    1.5,
                    "OK",
                    "NOERROR",
                    1,
                    1
                ],
                [
                    "(unknown)",
                    "99",
                    "TCP",
                    "IPv6",
                    "::1",
                    0,
                    "Timeout",
                    "23",
                    1,
                    0
                ],
            ])
        );
    }

    #[test]
    fn without_the_plugin_it_says_how_to_get_it() {
        let answer = answer(None, &Limits::new(None));
        let error: Value = serde_json::from_slice(&answer.body).unwrap();
        schema::table().check(&error);
        assert_eq!((answer.status, &error["status"]), (503, &json!(503)));
    }
}
