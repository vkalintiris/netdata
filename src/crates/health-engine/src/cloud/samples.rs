// SPDX-License-Identifier: GPL-3.0-or-later
//! Contents for the messages to Netdata Cloud: the edges, and some at random, which are the same in each run. `tests/cloud.txt`
//! has the bytes that C++ made of them, in the same order: a change here needs another file.

use super::{Definition, Entry, Provided, Snapshot, Status};

/// So many of each kind are random.
const RANDOM: usize = 12;

const NUMBERS: [u64; 11] = [
    0,
    1,
    127,
    128,
    16_383,
    16_384,
    i32::MAX as u64,
    // -1 and the least number, of 32 and of 64 bits
    u32::MAX as u64,
    1 << 31,
    u64::MAX,
    1 << 63,
];

const VALUES: [f64; 8] = [0.0, 1.0, -1.5, 0.1, 5e-324, 1e300, f64::MAX, f64::MIN];

/// The lengths at which that of the length changes, and some others.
const LENGTHS: [usize; 8] = [0, 0, 1, 8, 36, 127, 128, 300];

const STATUSES: [Status; 7] = [
    Status::Null,
    Status::Unknown,
    Status::Removed,
    Status::NotANumber,
    Status::Clear,
    Status::Warning,
    Status::Critical,
];

/// SplitMix64.
struct Random(u64);

impl Random {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut n = self.0;
        n = (n ^ (n >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        n = (n ^ (n >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        n ^ (n >> 31)
    }

    fn one_of<T: Copy>(&mut self, items: &[T]) -> T {
        items[(self.next() % items.len() as u64) as usize]
    }

    fn flag(&mut self) -> bool {
        self.next() & 1 == 1
    }

    /// An edge, or one with some number of bits.
    fn number(&mut self) -> u64 {
        match self.flag() {
            true => self.one_of(&NUMBERS),
            false => self.next() >> (self.next() % 64),
        }
    }

    fn value(&mut self) -> f64 {
        match self.flag() {
            true => self.one_of(&VALUES),
            false => self.next() as i64 as f64 / 1e15,
        }
    }

    fn status(&mut self) -> i32 {
        self.one_of(&STATUSES) as i32
    }

    /// Any bytes but NUL, which ends a text. So it is seldom UTF-8.
    fn text(&mut self) -> Vec<u8> {
        let length = self.one_of(&LENGTHS);
        (0..length).map(|_| (self.next() % 255) as u8 + 1).collect()
    }

    fn entry(&mut self) -> Entry {
        Entry {
            node_id: self.text(),
            claim_id: self.text(),
            chart: self.text(),
            name: self.text(),
            when: self.number(),
            config_hash: self.text(),
            utc_offset: self.number() as i32,
            timezone: self.text(),
            exec_path: self.text(),
            conf_source: self.text(),
            command: self.text(),
            duration: self.number() as u32,
            non_clear_duration: self.number() as u32,
            status: self.status(),
            old_status: self.status(),
            delay: self.number(),
            delay_up_to_timestamp: self.number(),
            last_repeat: self.number(),
            silenced: self.flag(),
            value_string: self.text(),
            old_value_string: self.text(),
            value: self.value(),
            old_value: self.value(),
            updated: self.flag(),
            rendered_info: self.text(),
            chart_context: self.text(),
            event_id: self.number(),
            transition_id: self.text(),
            chart_name: self.text(),
            summary: self.text(),
            alert_version: self.number(),
        }
    }

    fn snapshot(&mut self, alerts: u32) -> Snapshot {
        Snapshot {
            node_id: self.text(),
            claim_id: self.text(),
            chunks: self.number() as u32,
            chunk_size: alerts,
            chunk: self.number() as u32,
            alarms: (0..alerts).map(|_| self.entry()).collect(),
            snapshot_uuid: self.text(),
        }
    }

    fn definition(&mut self) -> Definition {
        Definition {
            alarm: self.text(),
            template: self.text(),
            on_chart: self.text(),
            classification: self.text(),
            r#type: self.text(),
            component: self.text(),
            os: self.text(),
            hosts: self.text(),
            plugin: self.text(),
            module: self.text(),
            charts: self.text(),
            lookup: self.text(),
            every: self.text(),
            units: self.text(),
            green: self.text(),
            red: self.text(),
            calculation_expr: self.text(),
            warning_expr: self.text(),
            critical_expr: self.text(),
            recipient: self.text(),
            exec: self.text(),
            delay: self.text(),
            repeat: self.text(),
            info: self.text(),
            options: self.text(),
            host_labels: self.text(),
            p_db_lookup_after: self.number() as i32,
            p_db_lookup_before: self.number() as i32,
            p_db_lookup_dimensions: self.text(),
            p_db_lookup_method: self.text(),
            p_db_lookup_options: self.text(),
            p_update_every: self.number() as i32,
            chart_labels: self.text(),
            summary: self.text(),
        }
    }
}

pub fn entries() -> Vec<Entry> {
    let mut random = Random(1);
    // an alert whose delay is below 0, in a time zone west of Greenwich
    let odd = Entry {
        utc_offset: -12_600,
        delay: -5_i64 as u64,
        value: f64::MAX,
        old_value: f64::MIN,
        ..Entry::default()
    };
    let mut entries = vec![Entry::default(), odd];
    entries.extend((0..RANDOM).map(|_| random.entry()));
    entries
}

pub fn snapshots() -> Vec<Snapshot> {
    let mut random = Random(2);
    let empty = Snapshot {
        chunk_size: 2,
        alarms: vec![Entry::default(); 2],
        ..Snapshot::default()
    };
    let mut snapshots = vec![Snapshot::default(), empty];
    snapshots.extend([0, 1, 2, 5].map(|alerts| random.snapshot(alerts)));
    snapshots
}

pub fn definitions() -> Vec<Provided> {
    let mut random = Random(3);
    let empty = Provided {
        config_hash: Vec::new(),
        config: Some(Definition::default()),
    };
    let mut definitions = vec![empty];
    definitions.extend((0..RANDOM).map(|_| Provided {
        config_hash: random.text(),
        config: Some(random.definition()),
    }));
    definitions
}
