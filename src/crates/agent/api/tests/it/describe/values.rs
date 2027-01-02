// SPDX-License-Identifier: GPL-3.0-or-later
//! Values of a description that the recording cannot show: of a virtual node, of a database on disk, of memory, and
//! the size of a large agent.

use std::sync::Arc;
use std::time::Instant;

use nd_base::DbMode;
use nd_memdb::{MemTier, MemoryMode};
use nd_model::{Chart, HostSpec, HostTier};
use nd_model_test::host_spec;
use nd_storage::{Tier, TierStatistics};
use serde_json::{Value, json};
use uuid::Uuid;

use super::{add_host, define, fixture, guid, model, seconds_now};

/// `cargo test --release -p nd-api --test it a_thousand_nodes -- --ignored --nocapture`
#[test]
#[ignore = "a measurement"]
fn a_thousand_nodes() {
    let (hosts, contexts) = model();
    let now = seconds_now();
    for i in 0..1000u128 {
        let name = if i == 0 {
            "agent".to_string()
        } else {
            format!("node{i}")
        };
        let host = add_host(&hosts, &name, Uuid::from_u128(i + 1), 8);
        define(&host, &name, now, 2, 0);
    }
    contexts.tick(seconds_now(), nd_contexts::Cloud::Unclaimed);
    while contexts.work() {}
    let f = fixture(hosts, contexts);
    for url in [
        "/api/v3/nodes",
        "/api/v3/contexts",
        "/api/v3/contexts?options=instances,dimensions,labels",
        "/api/v3/node_instances",
        "/api/v3/q?q=sda",
    ] {
        let mut times = Vec::new();
        let mut size = 0;
        for _ in 0..9 {
            let start = Instant::now();
            let (code, body) = f.get(url);
            times.push(start.elapsed());
            assert_eq!(code, 200);
            size = body.len();
        }
        times.sort();
        println!("{url}: median {:?}, {size} bytes", times[4]);
    }
}

/// The time in the queue of the web server is a part of the `timeout`.

#[test]
fn a_virtual_node_has_the_learning_and_the_correlations_of_its_agent() {
    let (hosts, contexts) = model();
    add_host(&hosts, "agent", guid("agent"), 10);
    // it says nothing about itself, as a virtual node does, and the stubs say that it is learned
    let other = add_host(&hosts, "learner", guid("arch"), 10);
    other.change_info(|info| info.system = Arc::default());
    let f = fixture(hosts, contexts);
    for url in ["/api/v2/nodes", "/api/v3/node_instances"] {
        let (_, body) = f.get(url);
        let body: Value = serde_json::from_str(&body).unwrap();
        for node in body["nodes"].as_array().unwrap() {
            let list = match node.get("instances") {
                Some(instances) => &instances[0]["capabilities"],
                None => &node["capabilities"],
            };
            let capability = |name: &str| {
                let all = list.as_array().unwrap();
                all.iter().find(|c| c["name"] == name).unwrap().clone()
            };
            let learns = node["nm"] == "learner";
            assert_eq!(
                capability("ml"),
                json!({"name": "ml", "version": 1, "enabled": learns}),
                "{url}"
            );
            assert_eq!(
                capability("mc"),
                json!({"name": "mc", "version": 1, "enabled": true}),
                "{url}"
            );
        }
    }
}

/// A tier on disk that has samples and space, and no limit of time.
struct OnDisk(MemTier);

impl Tier for OnDisk {
    fn mode(&self) -> DbMode {
        DbMode::DbEngine
    }
    fn metric(&self, id: &Uuid) -> Option<Arc<dyn nd_storage::Metric>> {
        self.0.metric(id)
    }
    fn metric_or_create(
        &self,
        id: &Uuid,
        update_every: u32,
        history: u32,
    ) -> Arc<dyn nd_storage::Metric> {
        self.0.metric_or_create(id, update_every, history)
    }
    fn retention(&self, id: &Uuid) -> Option<nd_storage::Retention> {
        self.0.retention(id)
    }
    fn delete_retention(&self, id: &Uuid) {
        self.0.delete_retention(id);
    }
    fn group(&self, id: u64) -> Arc<dyn nd_storage::MetricGroup> {
        self.0.group(id)
    }
    fn statistics(&self) -> TierStatistics {
        TierStatistics {
            disk_used: 1,
            disk_max: 100,
            first_time: Some(seconds_now() - 100),
            ..TierStatistics::default()
        }
    }
}

#[test]
fn no_limit_of_time_is_off() {
    let (hosts, contexts) = model();
    let guid = guid("agent").to_string();
    let engine = Arc::new(OnDisk(MemTier::new(MemoryMode::Alloc, 10, 1)));
    let spec = HostSpec {
        timezone: "Etc/UTC",
        mode: DbMode::DbEngine,
        history: 10,
        tiers: Box::new([HostTier {
            engine,
            grouping: 1,
        }]),
        ..host_spec(&guid, "agent")
    };
    hosts.define_localhost(&spec, seconds_now()).unwrap();
    let f = fixture(hosts, contexts);
    let (_, body) = f.get("/api/v2/info");
    let body: Value = serde_json::from_str(&body).unwrap();
    let tier = &body["agents"][0]["db_size"][0];
    assert_eq!(tier["requested_retention"], 0, "{body}");
    assert_eq!(tier["requested_retention_human"], "off");
}

#[test]
fn the_memory_of_charts_is_counted_with_dbengine() {
    let (hosts, contexts) = model();
    let host = add_host(&hosts, "agent", guid("agent"), 10);
    define(&host, "agent", seconds_now(), 10, 0);
    let f = fixture(hosts, contexts);
    let (_, body) = f.get("/api/v1/charts");
    let body: Value = serde_json::from_str(&body).unwrap();
    let counted = body["rrd_memory_bytes"].as_u64().unwrap();
    let charts = body["charts_count"].as_u64().unwrap();
    let dimensions = body["dimensions_count"].as_u64().unwrap();
    let structures =
        charts * size_of::<Chart>() as u64 + dimensions * size_of::<nd_model::Dimension>() as u64;
    assert!(charts > 0 && counted >= structures, "{counted}");
}
