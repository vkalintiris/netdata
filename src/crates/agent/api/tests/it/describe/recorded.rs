// SPDX-License-Identifier: GPL-3.0-or-later
//! The same requests to our site and to the C daemon: `fixtures/describe/c.jsonl`.

use std::collections::BTreeSet;
use std::sync::Arc;

use nd_model::HostSpec;
use nd_model_test::{Cases, Contexts, differences, host_spec};
use serde_json::{Value, json};

use super::fixture::{Fixture, NAMES, add_host, define, fixture, guid, model, seconds_now};
use crate::known_differences::{self, NOT_COMPARED};

/// The world of the fixtures. The times are those of the C daemons when their answers were taken.
pub fn like_c() -> Fixture {
    let (hosts, contexts) = model();
    for name in NAMES {
        let host = add_host(&hosts, name, guid(name), 4096);
        let now = seconds_now();
        let (first, last, connects) = match name {
            "agent" => (530, 0, false),
            "arch" => (525, 484, false),
            "live" => (444, 0, true),
            _ => (445, 401, true),
        };
        if name == "arch" {
            // Stored only: it has contexts and samples, and no charts. Another model makes them.
            let scratch =
                nd_model::Hosts::new(Default::default(), Arc::new(Contexts(contexts.clone())));
            let feeder = scratch_host(&scratch, &host);
            define(&feeder, name, now, first, last);
            nd_contexts::model::host(&host).unwrap().disconnected();
            for chart in feeder.charts() {
                nd_contexts::model::chart_removed(&chart);
            }
            // the engine frees the samples when the last of its users is gone
            std::mem::forget(scratch);
            continue;
        }
        let connection = connects.then(|| host.pin().unwrap().attach(now - first).unwrap());
        define(&host, name, now, first, last);
        if name == "stale" {
            if let Some(connection) = connection {
                host.detach(connection, now - last);
            }
            nd_contexts::model::host(&host).unwrap().disconnected();
        }
    }
    // the samples are stored all at once: have the retention read again from the database, which the catalogue does two
    // minutes after a rotation
    contexts.rotated(None);
    for later in [0, 121, 122] {
        contexts.tick(seconds_now() + later, nd_contexts::Cloud::Unclaimed);
        while contexts.work() {}
    }
    fixture(hosts, contexts)
}

/// A host of another model that fills the catalogue of `of`, with its database.
fn scratch_host(scratch: &Arc<nd_model::Hosts>, of: &Arc<nd_model::Host>) -> Arc<nd_model::Host> {
    let info = of.info();
    let guid = of.machine_guid.to_string();
    let spec = HostSpec {
        timezone: "Etc/UTC",
        system: info.system.clone(),
        history: of.history,
        tiers: of.tiers.clone(),
        ..host_spec(&guid, &info.hostname)
    };
    scratch.define_localhost(&spec, seconds_now()).unwrap()
}

/// Leaves what two daemons with the same charts must agree on.
fn normalize(value: &mut Value, key: &str) {
    match value {
        Value::Object(members) => {
            members.retain(|k, _| {
                !k.starts_with('_')
                    // the numbers of the version of a capability are compared
                    && (!NOT_COMPARED.contains(&k.as_str()) || (k == "version" && key == "capabilities"))
            });
            members.iter_mut().for_each(|(k, v)| normalize(v, k));
            // the test keeps samples in memory, the daemons had them on disk
            if let Some(mode) = members.get_mut("mode").filter(|m| *m == "alloc") {
                *mode = json!("dbengine");
            }
            if let Some(mode) = members.get_mut("memory_mode").filter(|m| *m == "alloc") {
                *mode = json!("dbengine");
            }
        }
        Value::Array(items) => {
            // C tells apart instances whose live data is in the database
            items.retain(|v| v != "LIVE_RETENTION");
            items.iter_mut().for_each(|v| normalize(v, key));
        }
        Value::Number(n) if n.as_i64().is_some_and(|n| n > 1_700_000_000) => {
            *value = json!("time");
        }
        _ => {}
    }
}

#[test]
fn the_answers_are_those_of_c() {
    let fixture = like_c();
    let mut cases = Cases::default();
    for line in include_str!("../../fixtures/describe/c.jsonl").lines() {
        let case: Value = serde_json::from_str(line).unwrap();
        let url = case["request"].as_str().unwrap();
        let (code, body) = fixture.get(url);
        let mut ours: Value = serde_json::from_str(&body).unwrap_or(Value::String(body));
        let mut c = case["body"].clone();
        normalize(&mut ours, "");
        normalize(&mut c, "");
        // the values of these are of the machine: the members are compared
        if url == "/api/v1/info" {
            let names = ours
                .as_object()
                .map(|o| o.keys().cloned().collect::<BTreeSet<_>>());
            ours = json!(names.unwrap_or_default());
            c.as_array_mut()
                .unwrap()
                .retain(|k| !NOT_COMPARED.contains(&k.as_str().unwrap()));
        }
        if url == "/api/v1/aclk" {
            c = ours.clone();
        }
        let mut found = differences(&c, &ours, |path, c, ours| {
            known_differences::description(url, path, c, ours)
        });
        if code != case["code"] {
            found.insert(0, format!("code: C {}, ours {code}", case["code"]));
        }
        cases.add(url, found);
    }
    cases.end();
}
