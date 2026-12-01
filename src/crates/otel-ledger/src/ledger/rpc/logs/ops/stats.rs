//! The `stats` answer on the wire, from the engine's counts
//! ([`sfsq::logs::Stats`]): the timeline's buckets, the values per key and
//! the `uncounted` issues.

use super::wire::{BucketWire, Issue, StatsRequest, TimelineWire, ValuesWire};

/// The sections of a `stats` answer and its `uncounted` issues.
pub(super) struct Built {
    pub(super) timeline: Option<TimelineWire>,
    pub(super) values: Option<Vec<ValuesWire>>,
    pub(super) issues: Vec<Issue>,
}

pub(super) fn build(request: &StatsRequest, stats: sfsq::logs::Stats) -> Built {
    let mut issues = Vec::new();

    let timeline = match (&request.timeline, stats.timeline) {
        (Some(asked), Some(counted)) => {
            let by_asked = asked.by.is_some();
            let mut buckets = Vec::with_capacity(counted.buckets.len());
            for bucket in counted.buckets {
                buckets.push(BucketWire {
                    start: bucket.start,
                    end: bucket.end,
                    count: bucket.count,
                    by: by_asked.then_some(bucket.by),
                    uncounted: counted.uncounted.map(|_| bucket.uncounted),
                    unlisted: counted.cut.then_some(bucket.unlisted),
                });
            }
            if let (Some(key), Some(uncounted)) = (&asked.by, counted.uncounted) {
                issues.push(Issue::Uncounted {
                    section: "timeline",
                    key: key.clone(),
                    records: uncounted.records,
                    files: uncounted.files,
                });
            }
            Some(TimelineWire {
                step: asked.step,
                origin: asked.origin,
                by: asked.by.clone(),
                buckets,
            })
        }
        _ => None,
    };

    let values = (!request.values.is_empty()).then(|| {
        let mut out = Vec::with_capacity(stats.values.len());
        for found in stats.values {
            let (key, uncounted, wire) = match found {
                sfsq::logs::KeyValues::Counted {
                    key,
                    matches,
                    null,
                    values,
                    truncated,
                    uncounted,
                } => {
                    let wire = ValuesWire::Countable {
                        key: key.clone(),
                        countable: true,
                        matches,
                        null,
                        values,
                        truncated,
                    };
                    (key, uncounted, wire)
                }
                sfsq::logs::KeyValues::NotCountable {
                    key,
                    distinct_at_least,
                    uncounted,
                } => {
                    let wire = ValuesWire::NotCountable {
                        key: key.clone(),
                        countable: false,
                        distinct_at_least,
                    };
                    (key, Some(uncounted), wire)
                }
            };
            if let Some(uncounted) = uncounted {
                issues.push(Issue::Uncounted {
                    section: "values",
                    key,
                    records: uncounted.records,
                    files: uncounted.files,
                });
            }
            out.push(wire);
        }
        out
    });

    Built {
        timeline,
        values,
        issues,
    }
}
