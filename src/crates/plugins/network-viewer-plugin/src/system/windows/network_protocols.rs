// SPDX-License-Identifier: GPL-3.0-or-later
//! The Function `network-protocols` of Windows: TCP and UDP by family, and each share of the SMB server. A number that a
//! transport does not have is zero, one that cannot be told is empty.

use std::time::Duration;

use nd_plugin::{Answer, function_table::charts};
use nd_text::fields::{Field, FieldFilter, FieldOptions, FieldSummary, FieldTransform, FieldType};

use crate::{
    cell::Cell,
    limits::{Limits, Stop},
    table::{self, Column, DESCENDING, STICKY, TEXT, VISIBLE},
};

pub const NAME: &str = "network-protocols";
pub const HELP: &str =
    "Windows TCP, UDP, and SMB Server Shares statistics grouped by transport and IP family";

/// Seconds until the table is asked for again.
const EVERY: u32 = 5;
/// Rates over less time say nothing.
pub const SHORTEST: Duration = Duration::from_secs(1);

/// The counters of `TCPv4` and `TCPv6`, in the order in which [`Row::of_transport`] takes them.
pub const TCP: [&str; 9] = [
    "Segments Received/sec",
    "Segments Sent/sec",
    "Connection Failures",
    "Connections Active",
    "Connections Established",
    "Connections Passive",
    "Connections Reset",
    "Segments/sec",
    "Segments Retransmitted/sec",
];

/// The same of `UDPv4` and `UDPv6`.
pub const UDP: [&str; 4] = [
    "Datagrams Received/sec",
    "Datagrams Sent/sec",
    "Datagrams Received Errors",
    "Datagrams No Port/sec",
];

/// The numbers of a row, in the order of the columns behind `Share`.
const NUMBERS: usize = 13;

/// The running totals of a share.
#[derive(Clone, Copy, Debug)]
pub struct Share {
    pub received: Option<u64>,
    pub sent: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Row {
    transport: &'static str,
    family: &'static str,
    share: String,
    numbers: [Option<u64>; NUMBERS],
}

impl Row {
    /// `values` are those of [`TCP`] or [`UDP`], which tell the two apart by their number.
    pub fn of_transport(family: &'static str, values: &[Option<u64>]) -> Option<Self> {
        let zero = Some(0);
        let (transport, numbers) = match *values {
            [
                received,
                sent,
                failures,
                active,
                established,
                passive,
                reset,
                total,
                again,
            ] => (
                "TCP",
                [
                    received,
                    sent,
                    failures,
                    active,
                    established,
                    passive,
                    reset,
                    total,
                    again,
                    zero,
                    zero,
                    zero,
                    zero,
                ],
            ),
            [received, sent, errors, no_port] => (
                "UDP",
                [
                    received, sent, errors, zero, zero, zero, zero, zero, zero, no_port, zero,
                    zero, zero,
                ],
            ),
            _ => return None,
        };
        Some(Self {
            transport,
            family,
            share: String::new(),
            numbers,
        })
    }
}

pub fn share_row(name: &str, trees: Option<u64>, received: Option<u64>, sent: Option<u64>) -> Row {
    let mut numbers = [Some(0); NUMBERS];
    let own = [trees, received, sent];
    for (place, value) in numbers.iter_mut().skip(NUMBERS - own.len()).zip(own) {
        *place = value;
    }
    Row {
        transport: "SMB",
        family: "",
        share: name.to_owned(),
        numbers,
    }
}

/// None for a total that went back or was not there before.
pub fn per_second(before: Option<u64>, now: Option<u64>, elapsed: Duration) -> Option<u64> {
    let more = now?.checked_sub(before?)?;
    let seconds = elapsed.as_secs_f64();
    (seconds > 0.0).then(|| (more as f64 / seconds).round() as u64)
}

pub fn answer(rows: Vec<Row>, limits: &Limits<'_>) -> Answer {
    if rows.is_empty() {
        return Answer::error(500, "cannot read the counters of TCP, UDP and SMB");
    }
    match table(rows, limits) {
        Ok(table) => Answer::json(table, EVERY.into()),
        Err(stop) => stop.answer("The table is too large."),
    }
}

fn table(rows: Vec<Row>, limits: &Limits<'_>) -> Result<Vec<u8>, Stop> {
    let mut json = table::begin(EVERY, HELP);
    table::rows(&mut json, columns(), rows.into_iter(), limits)?;
    json.member_add_string("default_sort_column", "Received");
    charts(
        &mut json,
        &[
            ("Traffic", &["Received", "Sent"]),
            ("SMB Traffic", &["ReceivedBytes", "SentBytes"]),
        ],
        &[
            ("Traffic", "Transport"),
            ("Traffic", "Family"),
            ("SMB Traffic", "Share"),
        ],
    );
    let groups = ["Transport", "Family", "Share"].map(|name| (name, name));
    table::group_by(&mut json, &groups);
    json.member_add_uint64("expires", crate::functions::now() + u64::from(EVERY));
    Ok(json.finalize())
}

const fn key(key: &'static str, name: &'static str) -> Field<'static> {
    Field {
        key,
        name,
        options: FieldOptions {
            unique_key: true,
            ..STICKY
        },
        ..TEXT
    }
}

const fn number(key: &'static str, name: &'static str, units: &'static str) -> Field<'static> {
    Field {
        key,
        name,
        kind: FieldType::Integer,
        transform: FieldTransform::Number,
        units: Some(units),
        sort: DESCENDING,
        summary: FieldSummary::Sum,
        filter: FieldFilter::Range,
        options: VISIBLE,
        ..TEXT
    }
}

#[rustfmt::skip]
fn columns() -> Vec<Column<Row>> {
    macro_rules! column {
        ($place:literal, $key:literal, $name:literal, $units:literal) => {
            Column::new(number($key, $name, $units), |row: &Row| Cell::number(row.numbers[$place]))
        };
    }
    vec![
        Column::new(key("Transport", "Transport Protocol"), |row: &Row| Cell::text(row.transport)),
        Column::new(key("Family", "IP Protocol Family"), |row| Cell::Text(row.family.into())),
        Column::new(key("Share", "SMB Share Name"), |row| Cell::Text(row.share.as_str().into())),
        column!(0, "Received", "Received (Segments/Datagrams)", "segments/datagrams/s"),
        column!(1, "Sent", "Sent (Segments/Datagrams)", "segments/datagrams/s"),
        column!(2, "Errors", "Errors (Failures/Rx Errors)", "errors"),
        column!(3, "ConnActive", "Active Connections Opened", "opens"),
        column!(4, "ConnEstablished", "Currently Established Connections", "connections"),
        column!(5, "ConnPassive", "Passive Connections Opened", "opens"),
        column!(6, "ConnReset", "Reset Connections", "resets"),
        column!(7, "SegsTotal", "Total Segments", "segments/s"),
        column!(8, "SegsRetransmitted", "Retransmitted Segments", "segments/s"),
        column!(9, "DatagramsNoPort", "Datagrams with No Port", "datagrams/s"),
        column!(10, "TreeConnects", "Active SMB Tree Connections", "connections"),
        column!(11, "ReceivedBytes", "Received Bytes", "bytes/s"),
        column!(12, "SentBytes", "Sent Bytes", "bytes/s"),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    #[test]
    fn the_table_is_that_of_the_c_plugin() {
        let some = |numbers: &[u64]| numbers.iter().copied().map(Some).collect::<Vec<_>>();
        let rows = vec![
            Row::of_transport("IPv4", &some(&[1, 2, 3, 4, 5, 6, 7, 8, 9])).unwrap(),
            Row::of_transport("IPv6", &[Some(1), None, Some(3), Some(4)]).unwrap(),
            share_row("C$", Some(1), None, Some(5)),
        ];
        let answer = table(rows, &Limits::new(None)).unwrap();
        let answer: Value = serde_json::from_slice(&answer).unwrap();
        assert_eq!(
            answer["data"],
            json!([
                ["TCP", "IPv4", "", 1, 2, 3, 4, 5, 6, 7, 8, 9, 0, 0, 0, 0],
                ["UDP", "IPv6", "", 1, null, 3, 0, 0, 0, 0, 0, 0, 4, 0, 0, 0],
                ["SMB", "", "C$", 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1, null, 5],
            ])
        );
        assert_eq!(answer["columns"]["SentBytes"]["index"], 15);
        crate::schema::table().check(&answer);
    }

    #[test]
    fn totals_become_rates() {
        let two = Duration::from_secs(2);
        assert_eq!(per_second(Some(10), Some(30), two), Some(10));
        assert_eq!(per_second(Some(30), Some(10), two), None);
        assert_eq!(per_second(None, Some(10), two), None);
        assert_eq!(Row::of_transport("IPv4", &[None; 3]), None);
    }
}
