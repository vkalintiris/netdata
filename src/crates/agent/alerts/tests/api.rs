// SPDX-License-Identifier: GPL-3.0-or-later
// From tests/health-engine/test_alert_rules_api.py of the branch at 5e09cda807: what the crate itself answers.
//! `/api/v1/rules` and `/api/v1/alerts`, and what the alerts of `health.d` and their API ask of these.

mod common;

use common::{LOCAL, Sim, WEB, usage};
use nd_alerts::{Data, Endpoint, Filter, OtherAlerts, Sums, Which};
use serde_json::{Value, json};
use uuid::Uuid;

fn node_id(guid: &str) -> [u8; 16] {
    Uuid::parse_str(guid).unwrap().into_bytes()
}

fn get(sim: &Sim, endpoint: Endpoint, node: Option<&str>, query: &str) -> (u16, Value) {
    let (status, text) = sim.alerts.respond(endpoint, node, query);
    (status, serde_json::from_str(&text).unwrap())
}

fn raised() -> Sim {
    let mut sim = Sim::new(&usage());
    sim.chart(LOCAL, "disk.root", "/");
    sim.chart(LOCAL, "disk.data", "/data");
    sim.load();
    sim.run(
        40,
        &[(LOCAL, "disk.root", 95.0), (LOCAL, "disk.data", 10.0)],
    );
    sim
}

#[test]
fn rules_and_alerts_of_prometheus() {
    let sim = raised();
    let (status, answer) = get(&sim, Endpoint::Alerts, None, "");
    assert_eq!((status, &answer["status"]), (200, &json!("success")));
    let alerts = answer["data"]["alerts"].as_array().unwrap();
    assert_eq!(alerts.len(), 1, "{answer}");
    assert_eq!(alerts[0]["state"], "firing");
    assert_eq!(alerts[0]["labels"]["alertname"], "disk_usage");
    assert_eq!(alerts[0]["annotations"]["summary"], "Disk / is 95% full");

    let (_, answer) = get(&sim, Endpoint::Rules, None, "");
    let group = &answer["data"]["groups"][0];
    assert_eq!(
        (&group["name"], &group["interval"]),
        (&json!("disks"), &json!(10.0))
    );
    let rule = &group["rules"][0];
    assert_eq!(
        (&rule["name"], &rule["type"]),
        (&json!("disk_usage"), &json!("alerting"))
    );
    assert_eq!(rule["alerts"].as_array().unwrap().len(), 1);

    let (_, answer) = get(
        &sim,
        Endpoint::Rules,
        None,
        "exclude_alerts=true&rule_group%5B%5D=disks",
    );
    assert_eq!(
        answer["data"]["groups"][0]["rules"][0]["alerts"],
        Value::Null
    );
    let (_, answer) = get(&sim, Endpoint::Rules, None, "rule_name[]=other");
    assert_eq!(answer["data"]["groups"], json!([]));
    let (status, answer) = get(&sim, Endpoint::Rules, None, "type=nothing");
    assert_eq!((status, &answer["status"]), (400, &json!("error")));
    let (_, answer) = get(&sim, Endpoint::Alerts, Some(WEB), "");
    assert_eq!(answer["data"]["alerts"], json!([]));

    // the same as typed values
    let listing = sim.alerts.listing();
    let Data::Alerts(alerts) = listing.alerts(Some(LOCAL)) else {
        panic!("alerts");
    };
    assert_eq!(alerts.len(), 1);
    let Data::Groups(groups) = listing.rules(None, &Filter::default()) else {
        panic!("groups");
    };
    assert_eq!(groups[0].rules.len(), 1);
}

#[test]
fn what_the_other_alerts_ask() {
    let mut sim = raised();
    let sums = sim.alerts.sums(&node_id(LOCAL));
    assert_eq!((sums.critical, sums.clear, sums.warning), (1, 1, 0));
    assert_eq!(sim.alerts.sums(&node_id(WEB)), Sums::default());

    let mut shown = Vec::new();
    sim.alerts.alerts(&node_id(LOCAL), &mut |alert| {
        shown.push((
            alert.chart.to_vec(),
            alert.status,
            alert.definition,
            alert.last_uuid,
        ));
    });
    assert_eq!(shown.len(), 2);
    let (chart, _, definition, transition) = shown
        .iter()
        .find(|one| one.1 == 4)
        .cloned()
        .expect("a raised one");
    assert_eq!(chart, b"disk.root");
    let definition = sim.alerts.definition(definition).expect("its rule");
    assert_eq!(definition.name.as_deref(), Some("disk_usage".as_bytes()));
    assert_eq!(definition.on.as_deref(), Some("context.disk".as_bytes()));

    let mut found = 0;
    sim.alerts
        .transitions(&Which::One(transition), &|| true, &mut |one| {
            assert_eq!((&*one.name, one.status), (&b"disk_usage"[..], 4));
            found += 1;
        });
    assert_eq!(found, 1);
    sim.run(
        30,
        &[(LOCAL, "disk.root", 10.0), (LOCAL, "disk.data", 10.0)],
    );
    let after = sim.alerts.sums(&node_id(LOCAL));
    assert_eq!((after.clear, after.critical), (2, 0));
    assert_eq!(after.alerts, sums.alerts);
    assert_ne!(after.transitions, sums.transitions);
}

#[test]
fn missing_data_says_since_when() {
    let mut sim = raised();
    sim.run(400, &[(LOCAL, "disk.data", 10.0)]);
    let mut info = Vec::new();
    sim.alerts.alerts(&node_id(LOCAL), &mut |alert| {
        if alert.chart == b"disk.root" {
            info = alert.info.to_vec();
            assert_eq!(alert.value, None);
        }
    });
    let info = String::from_utf8(info).unwrap();
    assert!(
        info.starts_with("No data since 2023-11-14 22:14 UTC, last value 95%"),
        "{info}"
    );
}
