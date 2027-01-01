// SPDX-License-Identifier: GPL-3.0-or-later
//! Reads the counters of Windows for `network-protocols`: TCP and UDP from the registry, and the shares of the SMB server
//! from PDH, because the registry puts their values under the wrong counters on some builds.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use nd_perfdata::{Block, Names, Sample};
use nd_sys::windows::{PdhCounters, perf_data, perf_names};

use crate::network_protocols::{Row, SHORTEST, Share, TCP, UDP, per_second, share_row};

/// The object, the counters of `network_protocols::tcp_row` or `udp_row`, and the family.
const TRANSPORTS: [(&str, &[&str], &str); 4] = [
    ("TCPv4", &TCP, "IPv4"),
    ("TCPv6", &TCP, "IPv6"),
    ("UDPv4", &UDP, "IPv4"),
    ("UDPv6", &UDP, "IPv6"),
];

const SHARES: &str = "SMB Server Shares";
const SHARE_COUNTERS: [&str; 3] = ["Received Bytes/sec", "Sent Bytes/sec", "Tree Connect Count"];

pub struct Counters {
    /// None when Windows does not tell the names of its counters.
    names: Option<Names>,
    buffer: Vec<u8>,
    /// The samples of the last reading, by object and counter.
    samples: HashMap<(usize, usize), Sample>,
    shares: Option<PdhCounters>,
    /// The running totals of the last reading, by share.
    totals: HashMap<String, Share>,
    last: Option<(Instant, Vec<Row>)>,
}

impl Counters {
    /// Reads once, so that the first answer has rates since now.
    pub fn new() -> Self {
        let mut counters = Self {
            names: perf_names().ok().map(|bytes| Names::parse(&bytes)),
            buffer: Vec::new(),
            samples: HashMap::new(),
            shares: None,
            totals: HashMap::new(),
            last: None,
        };
        counters.read(None);
        counters.last = Some((Instant::now(), Vec::new()));
        counters
    }

    /// Who asks again within a second gets the same ones.
    pub fn rows(&mut self) -> Vec<Row> {
        let elapsed = self.last.as_ref().map(|(time, _)| time.elapsed());
        if let Some((_, rows)) = &self.last
            && elapsed.is_some_and(|elapsed| elapsed < SHORTEST)
            && !rows.is_empty()
        {
            return rows.clone();
        }
        let rows = self.read(elapsed);
        self.last = Some((Instant::now(), rows.clone()));
        rows
    }

    fn read(&mut self, elapsed: Option<Duration>) -> Vec<Row> {
        let mut rows = self.transports();
        rows.extend(self.shares(elapsed));
        rows
    }

    /// A row for each object that the machine has.
    fn transports(&mut self) -> Vec<Row> {
        let Some(names) = &self.names else {
            return Vec::new();
        };
        let numbers: Vec<u32> = TRANSPORTS
            .iter()
            .filter_map(|(object, ..)| names.number(object))
            .collect();
        if perf_data(&numbers, &mut self.buffer).is_err() {
            return Vec::new();
        }
        let Ok(block) = Block::parse(&self.buffer) else {
            return Vec::new();
        };
        let mut rows = Vec::new();
        for (at, (object, counters, family)) in TRANSPORTS.iter().enumerate() {
            let Ok(Some(found)) = block.object(names, object) else {
                continue;
            };
            let Ok(Some(values)) = found.row() else {
                continue;
            };
            let mut of_counters = Vec::new();
            for (place, counter) in counters.iter().enumerate() {
                let now = found
                    .counter(names, counter)
                    .and_then(|counter| values.sample(&counter));
                let before = self.samples.get(&(at, place));
                let value = now.and_then(|now| now.value(before));
                of_counters.push(value.map(|value| value.round() as u64));
                if let Some(now) = now {
                    self.samples.insert((at, place), now);
                }
            }
            rows.extend(Row::of_transport(family, &of_counters));
        }
        rows
    }

    fn shares(&mut self, elapsed: Option<Duration>) -> Vec<Row> {
        if self.shares.is_none() {
            // the server service may start later
            self.shares = PdhCounters::open(SHARES, &SHARE_COUNTERS).ok();
        }
        let Some(counters) = &mut self.shares else {
            return Vec::new();
        };
        let Ok(found) = counters.read() else {
            return Vec::new();
        };
        let mut totals = HashMap::new();
        let mut rows = Vec::new();
        for (name, values) in found {
            // the sum of all would count each share twice
            if name.eq_ignore_ascii_case("_total") {
                continue;
            }
            let value = |place: usize| values.get(place).copied().flatten();
            let now = Share {
                received: value(0),
                sent: value(1),
            };
            let before = self.totals.get(&name);
            let rate =
                |of: fn(&Share) -> Option<u64>| per_second(before.and_then(of), of(&now), elapsed?);
            rows.push(share_row(
                &name,
                value(2),
                rate(|share| share.received),
                rate(|share| share.sent),
            ));
            totals.insert(name, now);
        }
        self.totals = totals;
        rows
    }
}
