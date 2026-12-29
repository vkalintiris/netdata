// SPDX-License-Identifier: GPL-3.0-or-later
// From the random runs of tests/health-engine/test_alert_rules.py and test_alert_rules_cloud.py of the branch at
// 5e09cda807, played against the crate.
//! Random rules over values that walk and stop: the crate tells what the engine alone tells of the same data, and Cloud
//! ends up knowing what the crate shows.

mod common;

use common::{BY_NODE, LOCAL, Sim, WEB};
use nd_alerts::OtherAlerts;
use nd_sqlite::rusqlite::{self, params};
use netdata_alert_rules::{
    engine::{Data, Engine, Saved},
    file::{self, Rule},
    query::{Labels, Query, Row},
    settings::Level,
};
use netdata_promql_engine::{
    EngineOptions,
    storage::{Cancellation, Control},
};
use std::{
    cell::Cell,
    collections::{BTreeMap, BTreeSet},
    ops::ControlFlow,
};
use uuid::Uuid;

/// xorshift64*: the same runs every time.
struct Random(Cell<u64>);

impl Random {
    fn new(seed: u64) -> Self {
        Self(Cell::new(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1))
    }

    /// In `from..=to`.
    fn number(&self, from: u64, to: u64) -> u64 {
        let mut state = self.0.get();
        state ^= state >> 12;
        state ^= state << 25;
        state ^= state >> 27;
        self.0.set(state);
        from + (state.wrapping_mul(0x2545_F491_4F6C_DD1D) >> 33) % (to - from + 1)
    }

    fn one<'a>(&self, of: &[&'a str]) -> &'a str {
        of[self.number(0, of.len() as u64 - 1) as usize]
    }
}

const CHARTS: [(&str, &str, &str); 6] = [
    (LOCAL, "disk.root", "/"),
    (LOCAL, "disk.data", "/data"),
    (LOCAL, "disk.home", "/home"),
    (WEB, "disk.root", "/"),
    (WEB, "disk.data", "/data"),
    (WEB, "disk.home", "/home"),
];

fn random_rules(random: &Random) -> String {
    let mut rules = Vec::new();
    for number in 0..random.number(1, 4) {
        let by = random.one(&[
            BY_NODE,
            "netdata_host_id, netdata_host_name, mount_point",
            "mount_point",
        ]);
        let inner = random.one(&[
            "context_disk",
            "avg_over_time(context_disk[1m])",
            "max_over_time(context_disk[30s])",
            "context_disk > 20",
        ]);
        let low = random.number(20, 80);
        let limits = match random.number(0, 1) {
            0 => format!("warning: {{above: {low}}}"),
            _ => format!(
                "warning: {{above: {low}, clear: {}}}, critical: {{above: {}}}",
                low - 10,
                low + 15
            ),
        };
        let more = match inner.contains('>') {
            true => ", no_data: clear",
            false => random.one(&[
                "",
                ", for: 30s",
                ", keep_firing_for: 40s",
                ", no_data: clear",
                ", no_data: {critical: 1m}",
                ", every: 7s",
            ]),
        };
        let aggregate = random.one(&["sum", "max", "min"]);
        rules.push(format!(
            "{{alert: rule{number}, expr: '{aggregate} by ({by}) ({inner})', {limits}{more}}}"
        ));
    }
    let interval = random.one(&["1s", "10s", "15s"]);
    format!(
        "groups: [{{name: g, interval: {interval}, rules: [{}]}}]",
        rules.join(", ")
    )
}

/// How long each step runs, and the values that its charts walk through.
type Step = (u64, Vec<(usize, Vec<f64>)>);

fn random_steps(random: &Random) -> Vec<Step> {
    let steps = (0..random.number(3, 8)).map(|_| {
        let mut values = Vec::new();
        for chart in 0..CHARTS.len() {
            if random.number(0, 4) > 0 {
                let walk = (0..random.number(1, 4)).map(|_| random.number(0, 100) as f64);
                values.push((chart, walk.collect()));
            }
        }
        (random.number(5, 90), values)
    });
    steps.collect()
}

fn started(text: &str, has_cloud: bool) -> Sim {
    let mut sim = Sim::with_cloud(text, has_cloud);
    sim.add_node(WEB, "web");
    if has_cloud {
        for node in &mut sim.state.borrow_mut().nodes {
            node.is_in_cloud = true;
        }
    }
    for (node, id, mount) in CHARTS {
        sim.chart(node, id, mount);
    }
    sim.load();
    sim
}

fn second(sim: &mut Sim, walk: &[(usize, Vec<f64>)], at: u64) {
    let values: Vec<_> = walk
        .iter()
        .map(|(chart, values)| {
            let (node, id, _) = CHARTS[*chart];
            (node, id, values[at as usize % values.len()])
        })
        .collect();
    sim.run(1, &values);
}

/// The data of the fake daemon, as the engine alone reads it.
struct Alone<'a> {
    sim: &'a Sim,
}

impl Data for Alone<'_> {
    fn rows(&self, query: &Query, time_ms: i64) -> Result<Vec<Row>, String> {
        let agent = self.sim.fake.agent();
        let reads = |_: &[u8]| true;
        let data = nd_promql::Data::new(&agent, &agent, &reads, false);
        let control = Control {
            cancellation: Cancellation::default(),
            deadline: None,
        };
        let mut rows = query.rows(&data, time_ms, &control)?;
        for row in &mut rows {
            // as the crate drops the noise of stored values
            row.value = format!("{:.14e}", row.value).parse().unwrap_or(row.value);
        }
        Ok(rows)
    }

    /// No chart of these runs goes away.
    fn removed(&self, _rule: &Rule, _labels: &Labels, _time_ms: i64) -> bool {
        false
    }
}

/// (second, alert, from, to, value)
type Change = (i64, String, String, String, Option<String>);

#[test]
fn the_crate_decides_as_the_engine_alone() {
    let mut changes = 0;
    for seed in 0..6 {
        let random = Random::new(seed);
        let text = random_rules(&random);
        let steps = random_steps(&random);
        let mut sim = started(&text, false);
        let options = EngineOptions::default();
        let file = file::parse(&text, options).expect("correct rules");
        let files = vec![("a.yaml".to_owned(), file)];
        let mut engine = Engine::new(files, Vec::new(), 60_000, Saved::starting_at(1));

        let mut expected: Vec<Change> = Vec::new();
        // as the crate, which ran once when the files were loaded
        engine.run(common::BEGIN * 1000, &Alone { sim: &sim });
        for (seconds, walk) in &steps {
            for at in 0..*seconds {
                second(&mut sim, walk, at);
                let now = sim.state.borrow().now;
                for message in engine.run(now * 1000, &Alone { sim: &sim }) {
                    let name = message.labels.iter().find(|label| label.0 == "alertname");
                    expected.push((
                        now - common::BEGIN,
                        name.expect("a name").1.clone(),
                        format!("{:?}", message.from),
                        format!("{:?}", message.to),
                        message.value.map(|value| format!("{value:.9}")),
                    ));
                }
            }
        }
        let told = sim.log().into_iter().filter(|one| one.from != "other");
        let mut got: Vec<Change> = told
            .map(|one| {
                let value = one.value.map(|value| format!("{value:.9}"));
                (one.at, one.alert, one.from, one.to, value)
            })
            .collect();
        got.sort();
        expected.sort();
        changes += expected.len();
        assert_eq!(got, expected, "seed {seed}: {text}");
    }
    assert!(changes > 50, "{changes}");
    assert_eq!(format!("{:?}", Level::Clear), "Clear");
}

/// An alert for Cloud: node, name, chart.
type Key = (Vec<u8>, String, String);

/// What Netdata Cloud makes of what the daemon sends, as its service for alerts does it.
#[derive(Default)]
struct Cloud {
    /// The status and time of the last entry.
    alerts: BTreeMap<Key, (i64, i64)>,
    /// Each message to people: whom, the status before and the new one.
    told: Vec<(Key, i64, i64)>,
    seen: Vec<(Key, i64, i64)>,
}

const REMOVED: i64 = -2;

/// The last entries of the rows that `which` picks: (alert, status, time).
fn entries(sim: &Sim, which: &str, values: impl rusqlite::Params) -> Vec<(Key, i64, i64)> {
    let database = sim.meta.as_deref().expect("a database").lock().unwrap();
    let sql = format!(
        "SELECT l.host_id, l.name, l.chart, d.new_status, d.when_key FROM health_log l \
         JOIN health_log_detail d ON d.health_log_id = l.health_log_id AND d.transition_id = l.last_transition_id {which}"
    );
    let mut found = Vec::new();
    database
        .query(&sql, values, |one| {
            let status = match one.get(3).unwrap() {
                rusqlite::types::Value::Real(real) => real as i64,
                rusqlite::types::Value::Integer(number) => number,
                other => panic!("{other:?}"),
            };
            let key = (
                one.get(0).unwrap(),
                one.get(1).unwrap(),
                one.get(2).unwrap(),
            );
            found.push((key, status, one.get(4).unwrap()));
            ControlFlow::Continue(())
        })
        .unwrap();
    found
}
const CLEAR: i64 = 1;
const WARNING: i64 = 3;

impl Cloud {
    /// The daemon sends what is queued, the last entry of each row. While Cloud is away it notes the versions and
    /// sends nothing.
    fn deliver(&mut self, sim: &Sim) {
        let (queued, is_away) = {
            let mut state = sim.state.borrow_mut();
            let mut queued: Vec<_> = state
                .queued
                .drain(..)
                .map(|one| (one.row, one.entry))
                .collect();
            queued.append(&mut state.resent);
            (queued, state.is_cloud_away)
        };
        for (row, entry) in queued {
            let found = entries(
                sim,
                "WHERE l.health_log_id = ? AND d.unique_id = ?",
                params![row, entry],
            );
            let Some((key, status, when)) = found.into_iter().next() else {
                continue;
            };
            if !is_away {
                self.take(key, status, when);
            }
            let database = sim.meta.as_deref().expect("a database").lock().unwrap();
            database
                .execute(
                    "INSERT OR REPLACE INTO alert_version (health_log_id, unique_id, status, version, date_submitted) \
                     VALUES (?, ?, ?, 1, 1)",
                    params![row, entry, status],
                )
                .unwrap();
        }
    }

    /// What the daemon sends when Cloud is back: all that was submitted and is not removed.
    fn snapshot(&mut self, sim: &Sim) {
        let all = entries(
            sim,
            "JOIN alert_version v ON v.health_log_id = d.health_log_id AND v.unique_id = d.unique_id \
             WHERE v.status <> -2",
            [],
        );
        let there: BTreeSet<Key> = all.iter().map(|one| one.0.clone()).collect();
        for (key, status, when) in all {
            self.take(key, status, when);
        }
        let gone: Vec<Key> = self
            .alerts
            .keys()
            .filter(|key| !there.contains(*key))
            .cloned()
            .collect();
        for key in gone {
            if let Some((before, _)) = self.alerts.remove(&key)
                && before >= WARNING
            {
                self.told.push((key, before, CLEAR));
            }
        }
    }

    fn take(&mut self, key: Key, status: i64, when: i64) {
        self.seen.push((key.clone(), status, when - common::BEGIN));
        let last = self.alerts.get(&key).copied();
        if last.is_some_and(|(_, last)| when < last) {
            return;
        }
        let before = last.map_or(CLEAR, |(status, _)| status);
        if status == REMOVED {
            if last.is_some_and(|(_, last)| last < when) {
                self.alerts.remove(&key);
            }
            return;
        }
        self.alerts.insert(key.clone(), (status, when));
        let up = status > before && status >= WARNING;
        let down = status < before && before >= WARNING;
        if up || down {
            self.told.push((key, before, status));
        }
    }

    fn raised(&self) -> BTreeSet<(Vec<u8>, String, String, i64)> {
        let raised = self
            .alerts
            .iter()
            .filter(|(_, (status, _))| *status >= WARNING);
        raised
            .map(|((node, name, chart), (status, _))| {
                (node.clone(), name.clone(), chart.clone(), *status)
            })
            .collect()
    }
}

/// The raised alerts that the dashboard shows.
fn shown(sim: &Sim) -> BTreeSet<(Vec<u8>, String, String, i64)> {
    let mut found = BTreeSet::new();
    for node in [LOCAL, WEB] {
        let node = Uuid::parse_str(node).unwrap().into_bytes();
        sim.alerts.alerts(&node, &mut |alert| {
            let status = i64::from(alert.status);
            if status >= WARNING {
                let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).into_owned();
                found.insert((node.to_vec(), text(alert.name), text(alert.chart), status));
            }
        });
    }
    found
}

#[test]
fn cloud_ends_up_knowing_what_is_shown() {
    let (mut told, mut raised) = (0, 0);
    for seed in 0..5_u64 {
        let random = Random::new(1002 + seed);
        let mut sim = started(&random_rules(&random), true);
        let mut cloud = Cloud::default();
        let mut steps = random_steps(&random);
        let parts = random.number(1, 4);
        for part in 0..parts {
            for (seconds, walk) in &steps {
                match random.number(0, 9) {
                    0 | 1 => {
                        sim.file("a.yaml", Some(&random_rules(&random)));
                        sim.load();
                        cloud.deliver(&sim);
                    }
                    2 | 3 => {
                        let was_away = sim.state.borrow().is_cloud_away;
                        sim.state.borrow_mut().is_cloud_away = !was_away;
                        if was_away {
                            cloud.snapshot(&sim);
                        }
                    }
                    _ => {}
                }
                for at in 0..*seconds {
                    second(&mut sim, walk, at);
                    cloud.deliver(&sim);
                }
            }
            steps = random_steps(&random);
            if part + 1 < parts {
                // it ends, in order or not, with messages that wait
                sim.restart(random.number(0, 1) == 0);
                cloud.deliver(&sim);
            }
        }
        if std::mem::take(&mut sim.state.borrow_mut().is_cloud_away) {
            cloud.snapshot(&sim);
        }
        // longer than the time after which Cloud hears that an alert which is well was removed
        let still: Vec<_> = (0..CHARTS.len())
            .map(|chart| (chart, vec![random.number(0, 100) as f64]))
            .collect();
        for at in 0..700 {
            second(&mut sim, &still, at);
            cloud.deliver(&sim);
        }
        assert_eq!(cloud.raised(), shown(&sim), "seed {seed}");
        // each start has one end, and nobody hears the same twice
        let mut levels: BTreeMap<&Key, i64> = BTreeMap::new();
        for (key, before, status) in &cloud.told {
            let last = levels.insert(key, *status).unwrap_or(CLEAR);
            let of_key: Vec<_> = cloud
                .seen
                .iter()
                .filter(|one| one.0 == *key)
                .map(|one| (one.1, one.2))
                .collect();
            assert!(
                last == *before && before != status,
                "seed {seed}: {} {}: {before}->{status}, had {last}: {of_key:?}",
                key.1,
                key.2
            );
        }
        told += cloud.told.len();
        raised += cloud.raised().len();
    }
    assert!(told > 20 && raised > 0, "{told} {raised}");
}
