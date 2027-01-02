// SPDX-License-Identifier: GPL-3.0-or-later
//! The charts of the C daemon for the same traffic and application files.
//!
//! The fixtures are answers of the C daemon (v2.13.0-2773-g5e09cda807), its stock `statsd.d` files and those in
//! `fixtures/statsd.d`, `dictionaries max unique dimensions = 4`. `udp.txt` went in datagrams of 9 lines and
//! `tcp.txt`, with an unterminated line added, over one connection, once a second for 14 seconds. `c_*.json` are the
//! charts of `statsd.plugin` from `/api/v1/charts`, each dimension with its value from `/api/v1/data`: during the
//! traffic, and about 7 seconds after it stopped. The `variant` pair had [`variant`] in its configuration.

use std::{collections::BTreeMap, path::Path};

use nd_base::Algorithm;
use nd_statsd::{Apps, ChartUpdate, Flush, Gaps, Options, Statsd};
use serde_json::Value;

fn fixture(name: &str) -> String {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
    std::fs::read_to_string(path.join(name)).unwrap()
}

fn apps() -> Apps {
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
    let stock = tempfile::tempdir().unwrap();
    std::fs::create_dir(stock.path().join("statsd.d")).unwrap();
    for name in ["asterisk.conf", "example.conf", "k6.conf"] {
        std::fs::copy(
            manifest
                .join("../../../collectors/statsd.plugin")
                .join(name),
            stock.path().join("statsd.d").join(name),
        )
        .unwrap();
    }
    Apps::load(&manifest.join("tests/fixtures"), stock.path())
}

fn options() -> Options {
    Options {
        dictionary_max_unique: 4,
        ..Options::default()
    }
}

fn variant() -> Options {
    Options {
        events_dimension: true,
        private_charts_matching: "!web.latency web.* tagged.* app.* z.*".into(),
        obsolete_after: 4,
        percentile: 75.5,
        decimal_detail: 100,
        gaps: Gaps {
            gauges: true,
            counters: true,
            ..Gaps::default()
        },
        ..options()
    }
}

fn send(statsd: &mut Statsd, now: i64) {
    let udp = fixture("udp.txt");
    for datagram in udp.lines().collect::<Vec<_>>().chunks(9) {
        statsd.process(datagram.join("\n").as_bytes(), now);
    }
    statsd.process(fixture("tcp.txt").as_bytes(), now);
    statsd.process(b"last.unterminated:1|c", now);
}

fn raw(flush: &Flush, id: &str, at: usize) -> Option<i64> {
    let update = flush.charts.iter().find(|u| u.chart.id == id)?;
    update.values[at]
}

/// Compares the definitions, and with `values` also what was stored, except the dimensions in `differ`.
fn compare(c: &str, flushes: &[Flush], differ: &[(&str, &str)], values: bool) {
    let c: BTreeMap<String, Value> = serde_json::from_str(&fixture(c)).unwrap();
    let mut mine: BTreeMap<&str, &ChartUpdate> = BTreeMap::new();
    for flush in flushes {
        for update in &flush.charts {
            mine.insert(&update.chart.id, update);
        }
        for id in &flush.obsolete {
            mine.remove(id.as_str());
        }
    }
    assert_eq!(
        mine.keys().copied().collect::<Vec<_>>(),
        c.keys().map(String::as_str).collect::<Vec<_>>()
    );

    let last = &flushes[flushes.len() - 1];
    let before = &flushes[flushes.len() - 2];
    for (id, expected) in &c {
        let chart = &mine[id.as_str()].chart;
        let text = |key: &str| expected[key].as_str().unwrap();
        assert_eq!(chart.name, text("name"), "{id}");
        assert_eq!(chart.type_id, text("type"), "{id}");
        assert_eq!(chart.family, text("family"), "{id}");
        assert_eq!(chart.context, text("context"), "{id}");
        // the API appends the name to the title; of two metrics with one chart id, C names the other one
        let title = text("title")
            .strip_suffix(&format!(" ({})", chart.name))
            .unwrap();
        if id != "statsd_a.b_gauge" {
            assert_eq!(chart.title, title, "{id}");
        }
        assert_eq!(chart.units, text("units"), "{id}");
        assert_eq!(chart.module, text("module"), "{id}");
        assert_eq!(
            chart.priority,
            expected["priority"].as_i64().unwrap(),
            "{id}"
        );
        assert_eq!(chart.chart_type.name(), text("chart_type"), "{id}");

        let dimensions = expected["dimensions"].as_object().unwrap();
        // the API leaves hidden dimensions out
        let shown: Vec<_> = chart.dimensions.iter().filter(|d| !d.hidden).collect();
        let mut ids: Vec<_> = shown.iter().map(|d| d.id.as_str()).collect();
        ids.sort_unstable();
        assert_eq!(ids, dimensions.keys().collect::<Vec<_>>(), "{id}");

        for (at, d) in chart.dimensions.iter().enumerate() {
            if d.hidden {
                continue;
            }
            assert_eq!(d.name, dimensions[&d.id]["name"].as_str().unwrap(), "{id}");
            if !values
                || chart.type_id == "netdata"
                || differ.contains(&(id.as_str(), d.id.as_str()))
            {
                continue;
            }
            let value = match (d.algorithm, raw(last, id, at)) {
                (Algorithm::Incremental, Some(value)) => {
                    raw(before, id, at).map(|b| (value - b).max(0))
                }
                (_, value) => value,
            };
            let mine = value.map(|v| v as f64 * f64::from(d.multiplier) / f64::from(d.divisor));
            let theirs = dimensions[&d.id]["value"].as_f64();
            match (mine, theirs) {
                (Some(m), Some(t)) => assert!(
                    (m - t).abs() <= 0.001 * t.abs().max(1.0),
                    "{id} {}: {m} {t}",
                    d.id
                ),
                // a silent metric has no value here; C may still show the stored one
                (None, _) => {}
                (m, t) => panic!("{id} {}: {m:?} {t:?}", d.id),
            }
        }
    }
}

/// Where C differs by intent: two sections of one chart id are one chart here, and C loses the values of all but one
/// of them; a single value has no deviation; a counter that went down gives a negative change before the database
/// sees it.
const DIFFER: &[(&str, &str)] = &[
    ("k6.http_reqs", "k6.http_reqs"),
    ("testapp.shared", "t1.c"),
    ("statsd_t.single_timer", "stddev"),
    ("statsd_tagged.t_timer", "stddev"),
    ("statsd_web.neg_counter", "counter"),
];

const START: i64 = 1_700_000_000;

fn run(options: Options) -> (Statsd, Vec<Flush>) {
    let mut statsd = Statsd::new(options, apps());
    let flushes = (1..=4)
        .map(|second| {
            let now = START + second;
            send(&mut statsd, now);
            statsd.flush(now)
        })
        .collect();
    (statsd, flushes)
}

#[test]
fn with_default_options_the_charts_are_those_of_c() {
    let (mut statsd, mut flushes) = run(options());
    compare("c_default.json", &flushes, DIFFER, true);
    flushes.extend((10..=11).map(|second| statsd.flush(START + second)));
    compare("c_default_idle.json", &flushes, DIFFER, true);
}

#[test]
fn with_other_options_the_charts_are_those_of_c() {
    let (mut statsd, mut flushes) = run(variant());
    // the rates of C in this run are uneven, because it stores gaps between them
    compare("c_variant.json", &flushes, DIFFER, false);
    flushes.extend((10..=11).map(|second| statsd.flush(START + second)));
    compare("c_variant_idle.json", &flushes, DIFFER, false);
}
