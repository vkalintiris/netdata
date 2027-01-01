// SPDX-License-Identifier: GPL-3.0-or-later
//! The Function `network-protocols`: what TCP and UDP do on this host, IPv4 and IPv6 together. On Linux, `proc.plugin`
//! has a Function of this name.

use std::{
    io,
    sync::{Mutex, PoisonError},
    time::{Duration, Instant},
};

use nd_plugin::{Answer, function_table::charts};
use nd_text::fields::{Field, FieldFilter, FieldOptions, FieldSummary, FieldTransform, FieldType};

use super::counters::{increase, read};
use crate::{
    cell::Cell,
    limits::{Limits, Stop},
    table::{self, Column, DESCENDING, STICKY, TEXT, VISIBLE},
};

pub const NAME: &str = "network-protocols";
pub const HELP: &str = "TCP and UDP statistics (IPv4 and IPv6 combined)";

/// Seconds until the table is asked for again.
const EVERY: u32 = 5;
/// Rates over less time say nothing. Who asks again so soon, or while another does, gets the same ones.
const SHORTEST: Duration = Duration::from_secs(1);

/// The numbers of a transport. What it does not have is zero.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Numbers {
    pub received: u64,
    pub sent: u64,
    pub errors: u64,
    pub active: u64,
    /// The only one that is not counted, but how many there are now.
    pub established: u64,
    pub passive: u64,
    pub reset: u64,
    pub retransmitted: u64,
    pub no_port: u64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Transports {
    /// `None` when the system does not tell it: then there is no row, rather than one of zeros.
    pub tcp: Option<Numbers>,
    pub udp: Numbers,
}

/// Makes rates of counters.
pub struct Sampler(Mutex<Option<Sample>>);

struct Sample {
    time: Instant,
    counters: Transports,
    /// Since the sample before.
    rates: Transports,
}

impl Sampler {
    /// The first rates are those since now.
    pub fn new() -> Self {
        let first = read().ok().map(|counters| Sample {
            time: Instant::now(),
            counters,
            rates: Transports::default(),
        });
        Self(Mutex::new(first))
    }

    fn rates(&self) -> io::Result<Transports> {
        let mut last = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let (counters, time) = (read()?, Instant::now());
        let mut now = match last.as_ref().map(|old| (old, time - old.time)) {
            None => Transports::default(),
            Some((old, elapsed)) if elapsed < SHORTEST => old.rates,
            Some((old, elapsed)) => Transports {
                tcp: counters
                    .tcp
                    .zip(old.counters.tcp)
                    .map(|(new, old)| rates(&new, &old, elapsed)),
                udp: rates(&counters.udp, &old.counters.udp, elapsed),
            },
        };
        if let Some(tcp) = counters.tcp {
            now.tcp.get_or_insert_default().established = tcp.established;
        }
        if last.as_ref().is_none_or(|old| time - old.time >= SHORTEST) {
            *last = Some(Sample {
                time,
                counters,
                rates: now,
            });
        }
        Ok(now)
    }
}

/// Per second.
fn rates(new: &Numbers, old: &Numbers, elapsed: Duration) -> Numbers {
    let rate = |of: fn(&Numbers) -> u64| {
        let more = increase(of(new), of(old));
        (more as f64 / elapsed.as_secs_f64()).round() as u64
    };
    Numbers {
        received: rate(|n| n.received),
        sent: rate(|n| n.sent),
        errors: rate(|n| n.errors),
        active: rate(|n| n.active),
        established: new.established,
        passive: rate(|n| n.passive),
        reset: rate(|n| n.reset),
        retransmitted: rate(|n| n.retransmitted),
        no_port: rate(|n| n.no_port),
    }
}

pub fn answer(sampler: &Sampler, limits: &Limits<'_>) -> Answer {
    let rates = match sampler.rates() {
        Ok(rates) => rates,
        Err(error) => return Answer::error(500, &format!("cannot read the counters: {error}")),
    };
    match table(rates, limits) {
        Ok(table) => Answer::json(table, EVERY.into()),
        Err(stop) => stop.answer("The table is too large."),
    }
}

fn table(rates: Transports, limits: &Limits<'_>) -> Result<Vec<u8>, Stop> {
    let mut json = table::begin(EVERY, HELP);
    let tcp = rates.tcp.map(|tcp| ("TCP", tcp));
    let rows = tcp.into_iter().chain([("UDP", rates.udp)]);
    table::rows(&mut json, columns(), rows, limits)?;
    json.member_add_string("default_sort_column", "Received");
    charts(
        &mut json,
        &[("Traffic", &["Received", "Sent"])],
        &[("Traffic", "Transport")],
    );
    table::group_by(&mut json, &[("Transport", "Transport")]);
    json.member_add_uint64("expires", crate::functions::now() + u64::from(EVERY));
    Ok(json.finalize())
}

type Row = (&'static str, Numbers);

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
    vec![
        Column::new(key("Transport", "Transport Protocol"), |row| Cell::text(row.0)),
        Column::new(key("Family", "IP Protocol Family"), |_| Cell::text("IPv4+IPv6")),
        Column::new(number("Received", "Received (Segments/Datagrams)", "segments/datagrams/s"),
            |row| Cell::Number(row.1.received)),
        Column::new(number("Sent", "Sent (Segments/Datagrams)", "segments/datagrams/s"),
            |row| Cell::Number(row.1.sent)),
        Column::new(number("Errors", "Errors (Failures/Rx Errors)", "errors"),
            |row| Cell::Number(row.1.errors)),
        Column::new(number("ConnActive", "Active Connections Opened", "opens"),
            |row| Cell::Number(row.1.active)),
        Column::new(number("ConnEstablished", "Currently Established Connections", "connections"),
            |row| Cell::Number(row.1.established)),
        Column::new(number("ConnPassive", "Passive Connections Opened", "opens"),
            |row| Cell::Number(row.1.passive)),
        Column::new(number("ConnReset", "Reset Connections", "resets"),
            |row| Cell::Number(row.1.reset)),
        Column::new(number("SegsTotal", "Total Segments", "segments/s"),
            // only TCP has segments
            |row| Cell::Number(if row.0 == "TCP" { row.1.received + row.1.sent } else { 0 })),
        Column::new(number("SegsRetransmitted", "Retransmitted Segments", "segments/s"),
            |row| Cell::Number(row.1.retransmitted)),
        Column::new(number("DatagramsNoPort", "Datagrams with No Port", "datagrams/s"),
            |row| Cell::Number(row.1.no_port)),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    #[test]
    fn counters_become_rates() {
        let numbers = |received, sent, errors, established| Numbers {
            received,
            sent,
            errors,
            established,
            ..Numbers::default()
        };
        let (old, new) = (numbers(10, 100, 5, 9), numbers(40, 103, 9, 7));
        let expected = numbers(15, 2, 2, 7);
        assert_eq!(rates(&new, &old, Duration::from_secs(2)), expected);
    }

    #[test]
    fn who_asks_too_soon_gets_the_same_rates() {
        let sampler = Sampler::new();
        let change = |change: fn(&mut Sample)| change(sampler.0.lock().unwrap().as_mut().unwrap());
        change(|sample| sample.rates.udp.received = 1 << 60);
        assert_eq!(sampler.rates().unwrap().udp.received, 1 << 60);
        change(|sample| sample.time -= SHORTEST);
        assert!(sampler.rates().unwrap().udp.received < 1 << 60);
    }

    #[test]
    fn the_table_has_a_row_for_each_transport() {
        let all = Numbers {
            received: 1,
            sent: 2,
            errors: 3,
            active: 4,
            established: 5,
            passive: 6,
            reset: 7,
            retransmitted: 8,
            no_port: 9,
        };
        let rates = Transports {
            tcp: Some(all),
            udp: all,
        };
        let answer = table(rates, &Limits::new(None)).unwrap();
        let answer: Value = serde_json::from_slice(&answer).unwrap();
        assert_eq!(
            answer["data"],
            json!([
                ["TCP", "IPv4+IPv6", 1, 2, 3, 4, 5, 6, 7, 3, 8, 9],
                ["UDP", "IPv4+IPv6", 1, 2, 3, 4, 5, 6, 7, 0, 8, 9],
            ])
        );
        assert_eq!(answer["columns"]["ConnReset"]["index"], 8);
    }

    #[test]
    fn without_the_counters_of_tcp_there_is_no_row_of_it() {
        let rates = Transports::default();
        let answer = table(rates, &Limits::new(None)).unwrap();
        let answer: Value = serde_json::from_slice(&answer).unwrap();
        crate::schema::table().check(&answer);
        assert_eq!(answer["data"].as_array().unwrap().len(), 1);
        assert_eq!(answer["data"][0][0], "UDP");
    }
}
