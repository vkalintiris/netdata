// SPDX-License-Identifier: GPL-3.0-or-later
//! Metrics for the tests of the parts that the public interface cannot reach.

use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

use nd_base::{Seconds, StoragePoint};
use nd_storage::{Collector, Cursor, Metric, MetricGroup, Priority, Retention};
use uuid::Uuid;

use crate::request::{Context, Instance, MetricInput, Node, Role, Tier};

pub(crate) const START: Seconds = 1_700_000_000;

/// One value over `seconds`; counts the queries that were opened on it.
struct Flat {
    value: f64,
    seconds: Seconds,
    opened: Arc<AtomicUsize>,
}

struct Once(Option<StoragePoint>, Seconds);

impl Cursor for Once {
    fn next(&mut self) -> Option<StoragePoint> {
        self.0.take()
    }

    fn extend_to_optimal_before(&mut self) -> Seconds {
        self.1
    }
}

impl Metric for Flat {
    fn id(&self) -> Uuid {
        Uuid::nil()
    }

    fn retention(&self) -> Option<Retention> {
        Some(Retention {
            first: START + 1,
            last: START + self.seconds,
        })
    }

    fn update_every(&self) -> u32 {
        1
    }

    fn collect(&self, _: u32, _: &Arc<dyn MetricGroup>) -> Box<dyn Collector> {
        unreachable!("queries do not collect")
    }

    fn query(&self, _: Seconds, before: Seconds, _: Priority) -> Box<dyn Cursor> {
        self.opened.fetch_add(1, Ordering::SeqCst);
        let point = StoragePoint {
            start_time: START,
            end_time: START + self.seconds,
            sum: self.value,
            min: self.value,
            max: self.value,
            count: 1,
            ..StoragePoint::GAP
        };
        Box::new(Once(Some(point), before))
    }

    fn page_time_to_close(&self) -> Option<Seconds> {
        None
    }
}

/// `count` instances of one dimension, each with a label value of its own. The value of each is its index.
pub(crate) fn inputs(
    count: usize,
    seconds: Seconds,
    opened: &Arc<AtomicUsize>,
) -> Vec<MetricInput> {
    let node = Arc::new(Node {
        machine_guid: "guid".to_string(),
        hostname: "node".to_string(),
        node_id: None,
    });
    let context = Arc::new(Context {
        id: "c".to_string(),
        title: "c".to_string(),
        units: "u".to_string(),
    });
    (0..count)
        .map(|i| MetricInput {
            instance: Arc::new(Instance {
                id: format!("i{i}"),
                name: format!("i{i}"),
                units: "u".to_string(),
                update_every: 1,
                labels: vec![("key".to_string(), format!("v{i}"))],
                alerts: Vec::new(),
                node: node.clone(),
                context: context.clone(),
            }),
            id: "d".into(),
            name: "d".into(),
            priority: 0,
            stored_as_rate: false,
            role: Role::Selected,
            tiers: vec![Some(Tier {
                metric: Arc::new(Flat {
                    value: i as f64,
                    seconds,
                    opened: opened.clone(),
                }),
                update_every: 1,
            })],
            last_value: None,
        })
        .collect()
}
