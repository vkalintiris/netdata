// SPDX-License-Identifier: GPL-3.0-or-later
//! The values of the processes of a cgroup, summed. The plugin publishes each interval of a process until the next one,
//! and a process can move: what was counted is remembered by process, so that it counts once.

use std::collections::HashMap;

use ebpf_shm::{Process, Published};

/// The page cache of a cgroup during the last interval.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Cachestat {
    /// Percent of the accesses that the cache served; 100 when there was none.
    pub ratio: u64,
    pub dirty: i64,
    pub hit: i64,
    pub miss: i64,
}

/// The directory cache during the last interval.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Dcstat {
    /// Percent of the references that were found; 0 when there was none.
    pub ratio: u64,
    pub reference: u64,
    pub slow: u64,
    pub not_found: u64,
}

/// Calls on files, in 1/[`FD_SCALE`] of a call each second.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Fd {
    pub open: i64,
    pub close: i64,
    pub open_errors: i64,
    pub close_errors: i64,
}

/// So that rates of processes can be added without losing the fractions.
pub const FD_SCALE: u64 = 1_000_000_000;

/// Traffic during the last interval of the plugin, which is `update_every` seconds long.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Socket {
    pub bytes_sent: u64,
    pub bytes_received: u64,
    pub tcp_sent: u64,
    pub tcp_received: u64,
    pub retransmit: u64,
    pub udp_sent: u64,
    pub udp_received: u64,
    pub connections_v4: u64,
    pub connections_v6: u64,
    /// Zero when no process says it.
    pub update_every: u32,
}

/// The interval of the page cache of a process that was counted.
type Interval = (u64, [u8; 32]);

/// What was counted of each process, for one module.
struct Charges<T>(HashMap<u32, (bool, T)>);

impl<T> Default for Charges<T> {
    fn default() -> Self {
        Self(HashMap::new())
    }
}

impl<T: Copy + PartialEq + Default> Charges<T> {
    /// Whether this interval of the process is new; then it is remembered.
    fn take(&mut self, pid: u32, interval: T) -> bool {
        let (seen, last) = self.0.entry(pid).or_default();
        *seen = true;
        if *last == interval {
            return false;
        }
        *last = interval;
        true
    }

    /// Forgets the processes that no cgroup had, unless what was counted is still published: they may come back.
    fn prune(&mut self, published: impl Fn(u32) -> Option<T>) {
        self.0.retain(|pid, (seen, last)| {
            std::mem::take(seen) || published(*pid).as_ref() == Some(last)
        });
    }

    fn clear(&mut self) {
        self.0.clear();
    }
}

fn percent_of_hits(hits: u64, misses: u64) -> u64 {
    if misses == 0 {
        return 100;
    }
    let total = u128::from(hits) + u128::from(misses);
    (u128::from(hits) * 100 / total) as u64
}

#[derive(Default)]
pub(super) struct CachestatSum(Charges<Interval>);

impl CachestatSum {
    fn interval(row: &Process) -> Interval {
        (row.page_cache.ct, row.page_cache.ends)
    }

    pub fn of(&mut self, pids: &[u32], published: &Published<'_, Process>) -> Cachestat {
        let mut sum = Cachestat::default();
        for row in pids.iter().filter_map(|pid| published.process(*pid)) {
            let sample = &row.page_cache;
            if sample.ct == 0 || (sample.hits, sample.misses, sample.dirty) == (0, 0, 0) {
                continue;
            }
            if self.0.take(row.pid, Self::interval(row)) {
                sum.hit = sum.hit.wrapping_add(sample.hits);
                sum.miss = sum.miss.wrapping_add(sample.misses);
                sum.dirty = sum.dirty.wrapping_add(sample.dirty);
            }
        }
        sum.ratio = percent_of_hits(sum.hit as u64, sum.miss as u64);
        sum
    }

    pub fn prune(&mut self, published: &Published<'_, Process>) {
        self.0
            .prune(|pid| published.process(pid).map(Self::interval));
    }

    pub fn clear(&mut self) {
        self.0.clear();
    }
}

#[derive(Default)]
pub(super) struct DcstatSum(Charges<u64>);

impl DcstatSum {
    pub fn of(&mut self, pids: &[u32], published: &Published<'_, Process>) -> Dcstat {
        let mut sum = Dcstat::default();
        for row in pids.iter().filter_map(|pid| published.process(*pid)) {
            let dc = &row.directory_cache;
            if dc.ct == 0 {
                continue;
            }
            let reference = dc.now.all.saturating_sub(dc.before.all);
            let slow = dc.now.slow.saturating_sub(dc.before.slow);
            let not_found = dc.now.not_found.saturating_sub(dc.before.not_found);
            if (reference, slow, not_found) == (0, 0, 0) || !self.0.take(row.pid, dc.ct) {
                continue;
            }
            sum.reference = sum.reference.wrapping_add(reference);
            sum.slow = sum.slow.wrapping_add(slow);
            sum.not_found = sum.not_found.wrapping_add(not_found);
        }
        if sum.reference > 0 {
            let found = u128::from(sum.reference.saturating_sub(sum.not_found));
            sum.ratio = (found * 100 / u128::from(sum.reference)) as u64;
        }
        sum
    }

    pub fn prune(&mut self, published: &Published<'_, Process>) {
        self.0
            .prune(|pid| published.process(pid).map(|row| row.directory_cache.ct));
    }

    pub fn clear(&mut self) {
        self.0.clear();
    }
}

fn rate(calls: u32, seconds: u32) -> i64 {
    let rate = u64::from(calls) * FD_SCALE / u64::from(seconds.max(1));
    i64::try_from(rate).unwrap_or(i64::MAX)
}

/// What is known of the files of a process.
#[derive(Default)]
struct Token {
    ct: u64,
    /// The sample of a new interval holds until this sum, however late the next publication is.
    until: u64,
    seen: u64,
    update_every: u32,
    rates: Fd,
}

/// Calls on files are published for an interval of their own, which can be longer than that of the charts: the rate of a
/// sample is held for as long.
#[derive(Default)]
pub(super) struct FdSum {
    tokens: HashMap<u32, Token>,
    /// Sums made until now.
    sums: u64,
    errors: bool,
}

impl FdSum {
    /// Whether the plugin counts errors. When it stops to, their held rates go.
    pub fn count_errors(&mut self, errors: bool) {
        if errors == self.errors {
            return;
        }
        self.errors = errors;
        if !errors {
            for token in self.tokens.values_mut() {
                token.rates.open_errors = 0;
                token.rates.close_errors = 0;
            }
        }
    }

    pub fn start(&mut self) {
        self.sums += 1;
    }

    pub fn of(&mut self, pids: &[u32], published: &Published<'_, Process>, chart_every: u32) -> Fd {
        let chart_every = chart_every.max(1);
        let now = self.sums;
        let mut sum = Fd::default();
        for &pid in pids {
            let sample = published
                .process(pid)
                .map(|row| &row.files)
                .filter(|fd| fd.ct != 0);
            let every = match sample {
                Some(fd) if fd.update_every != 0 => fd.update_every,
                _ => chart_every,
            };
            if sample.is_none() && !self.tokens.contains_key(&pid) {
                continue;
            }
            let token = self.tokens.entry(pid).or_default();
            // a process that moves can be seen in both cgroups at once
            if token.seen == now {
                continue;
            }
            token.seen = now;
            let Some(sample) = sample else { continue };
            token.update_every = every;
            if sample.ct > token.ct {
                token.rates.open = rate(sample.opened, every);
                token.rates.close = rate(sample.closed, every);
                if self.errors {
                    token.rates.open_errors = rate(sample.open_failed, every);
                    token.rates.close_errors = rate(sample.close_failed, every);
                }
                let holds = u64::from(every).div_ceil(u64::from(chart_every));
                token.until = now + holds - 1;
                token.ct = sample.ct;
            }
            if now <= token.until {
                let rates = token.rates;
                sum.open = sum.open.saturating_add(rates.open);
                sum.close = sum.close.saturating_add(rates.close);
                sum.open_errors = sum.open_errors.saturating_add(rates.open_errors);
                sum.close_errors = sum.close_errors.saturating_add(rates.close_errors);
            }
        }
        sum
    }

    /// Forgets processes that were not seen for an interval, unless what was counted is still published.
    pub fn prune(&mut self, published: &Published<'_, Process>, chart_every: u32) {
        let now = self.sums;
        let chart_every = u64::from(chart_every.max(1));
        self.tokens.retain(|pid, token| {
            let every = match u64::from(token.update_every) {
                0 => chart_every,
                every => every,
            };
            let grace = every.div_ceil(chart_every).max(2);
            now.saturating_sub(token.seen) <= grace
                || published
                    .process(*pid)
                    .is_some_and(|row| row.files.ct == token.ct)
        });
    }
}

/// The traffic is published as what happened in an interval: it is summed as it is, while the interval lasts.
pub(super) fn socket(pids: &[u32], published: &Published<'_, Process>, chart_every: u32) -> Socket {
    let mut sum = Socket::default();
    for row in pids.iter().filter_map(|pid| published.process(*pid)) {
        let sample = &row.sockets;
        let every = match sample.update_every {
            0 => chart_every,
            every => every,
        };
        if published.age < u64::from(every) * 1_000_000 {
            sum.bytes_sent = sum.bytes_sent.wrapping_add(sample.bytes_sent);
            sum.bytes_received = sum.bytes_received.wrapping_add(sample.bytes_received);
            sum.tcp_sent = sum.tcp_sent.wrapping_add(sample.tcp_sent);
            sum.tcp_received = sum.tcp_received.wrapping_add(sample.tcp_received);
            sum.retransmit = sum.retransmit.wrapping_add(sample.retransmitted);
            sum.udp_sent = sum.udp_sent.wrapping_add(sample.udp_sent);
            sum.udp_received = sum.udp_received.wrapping_add(sample.udp_received);
            sum.connections_v4 = sum.connections_v4.wrapping_add(sample.connections_v4);
            sum.connections_v6 = sum.connections_v6.wrapping_add(sample.connections_v6);
        }
        if sample.update_every != 0 {
            sum.update_every = sample.update_every;
        }
    }
    sum
}
