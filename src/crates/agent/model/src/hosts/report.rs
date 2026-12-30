// SPDX-License-Identifier: GPL-3.0-or-later
//! Counts of everything, and how far back the database of this daemon goes.

use nd_base::{DbMode, Seconds};

use crate::Hosts;

/// Over all hosts. How many contexts are unique is known to the contexts only.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Counts {
    pub hosts: usize,
    /// Fed by a child or a plugin now.
    pub receiving: usize,
    /// Sent to a parent now.
    pub sending: usize,
    /// Not collected now.
    pub archived: usize,
    pub collected_metrics: u64,
    pub collected_instances: u64,
    pub collected_contexts: u64,
    pub metrics: u64,
    pub instances: u64,
    pub contexts: u64,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TierReport {
    pub mode: DbMode,
    /// The seconds of one point.
    pub granularity: u64,
    pub metrics: u64,
    pub samples: u64,
    pub disk_used: u64,
    pub disk_max: u64,
    /// Zero when the tier is not on disk.
    pub disk_percent: f64,
    /// Zero when there is no data yet.
    pub first_time: Seconds,
    pub last_time: Seconds,
    pub retention: Seconds,
    /// Only for tiers on disk that have data.
    pub limits: Option<TierLimits>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TierLimits {
    /// Zero when time is not limited.
    pub requested: Seconds,
    /// How long samples will be kept if they go on arriving as before.
    pub expected: Seconds,
}

const DAY: Seconds = 86400;
/// A nearly empty tier would promise centuries.
const MAX_EXPECTED: Seconds = 25 * 365 * DAY;

impl TierReport {
    /// A retention for people: days, hours or minutes.
    pub fn text(retention: Seconds) -> String {
        let unit = if retention > 60 * DAY {
            DAY
        } else if retention > DAY {
            3600
        } else {
            60
        };
        let rounded = retention
            .saturating_add(unit - 1)
            .div_euclid(unit)
            .saturating_mul(unit);
        nd_text::duration::format(rounded, "s", false).unwrap_or_default()
    }
}

impl Hosts {
    pub fn counts(&self) -> Counts {
        let mut counts = Counts::default();
        for host in self.all() {
            let data = host.hooks().host_data(&host);
            counts.hosts += 1;
            if host.is_online() {
                counts.receiving += usize::from(!host.is_localhost);
                counts.collected_metrics += data.collected_metrics;
                counts.collected_instances += data.collected_instances;
                counts.collected_contexts += data.collected_contexts;
            } else {
                counts.archived += 1;
            }
            counts.sending += usize::from(data.is_streaming);
            counts.metrics += data.metrics;
            counts.instances += data.instances;
            counts.contexts += data.contexts;
        }
        counts
    }

    /// For each tier of this host, highest resolution first.
    pub fn retention_report(&self, now: Seconds) -> Vec<TierReport> {
        let Some(host) = self.localhost() else {
            return Vec::new();
        };
        let update_every = u64::from(host.info().update_every);
        host.tiers
            .iter()
            .map(|tier| {
                let has = tier.engine.statistics();
                let mode = tier.engine.mode();
                let disk_max = if has.disk_max == 0 && mode == DbMode::DbEngine {
                    has.disk_free.saturating_add(has.disk_used)
                } else {
                    has.disk_max
                };
                let disk_percent = if disk_max == 0 {
                    0.0
                } else {
                    has.disk_used as f64 * 100.0 / disk_max as f64
                };
                let first_time = has.first_time.unwrap_or(0).max(0);
                let retention = if first_time > 0 && first_time < now {
                    now - first_time
                } else {
                    0
                };
                let limits = (retention > 0 && (has.disk_used != 0 || disk_max != 0)).then(|| {
                    let requested = has.max_retention.unwrap_or(0);
                    let by_space = if disk_percent > 0.0 {
                        // the cast saturates
                        let expected = (retention as f64 * 100.0 / disk_percent) as Seconds;
                        expected.min(MAX_EXPECTED.max(requested))
                    } else {
                        0
                    };
                    TierLimits {
                        requested,
                        expected: if requested == 0 {
                            by_space
                        } else {
                            by_space.min(requested)
                        },
                    }
                });
                TierReport {
                    mode,
                    granularity: update_every * u64::from(tier.grouping),
                    metrics: has.metrics,
                    samples: has.samples,
                    disk_used: has.disk_used,
                    disk_max,
                    disk_percent,
                    first_time,
                    last_time: now,
                    retention,
                    limits,
                }
            })
            .collect()
    }
}
