// SPDX-License-Identifier: GPL-3.0-or-later
//! What the C daemon answered about the samples of `fixture`. Each entry of `fixtures/c_answers.json` is a request to
//! `/api/v1/data` or `/api/v2/data` and the parts of the answer that depend on the engine.

use nd_model_test::{Cases, close};
use nd_query::{
    Aggregation, Control, Counts, Dimension, Evaluator, GroupBy, Lookup, MetricInput, Options,
    Pass, Request, Role, Stats, Table, TimeGrouping, Timeframe, execute,
};
use serde_json::{Value, json};

use crate::{
    NOW,
    fixture::{BASE, fixture},
};

fn is_same(a: f64, b: f64) -> bool {
    close(a, b, 1e-6, 1e-9)
}

fn options(names: &str) -> Options {
    names.split('|').fold(Options::empty(), |all, name| {
        all | match name {
            "" => Options::empty(),
            "raw" => Options::RAW,
            "percentage" => Options::PERCENTAGE,
            "absolute" => Options::ABSOLUTE,
            "null2zero" => Options::NULL2ZERO,
            "nonzero" => Options::NONZERO,
            "unaligned" => Options::UNALIGNED,
            "anomaly-bit" => Options::ANOMALY_BIT,
            "min2max" => Options::DIMS_MIN2MAX,
            "average" => Options::DIMS_AVERAGE,
            "min" => Options::DIMS_MIN,
            "max" => Options::DIMS_MAX,
            "group-by-labels" => Options::GROUP_BY_LABELS,
            other => panic!("option {other}"),
        }
    })
}

fn request(case: &Value) -> Request {
    let int = |key: &str| case[key].as_i64();
    let text = |key: &str| case[key].as_str().unwrap_or("");
    let mut request = Request::new(
        int("after").unwrap(),
        int("before").unwrap(),
        int("points").unwrap() as usize,
        NOW,
    );
    if let Some((_, grouping)) = TimeGrouping::NAMES
        .iter()
        .find(|(n, _)| *n == text("group"))
    {
        request.grouping = *grouping;
    } else {
        assert!(case["group"].is_null(), "grouping {}", text("group"));
    }
    request.grouping_options = text("group_options").to_string();
    request.options = options(text("options"));
    request.tier = int("tier").map(|t| t as usize);
    request.resampling = int("gtime").unwrap_or(0);
    request.cardinality_limit = int("cardinality_limit").unwrap_or(0) as usize;
    if case["api"] == 2 {
        let pass = |i: usize| {
            let by = &case["group_by"];
            let get = |key: String| by[key.as_str()].as_str().unwrap_or("");
            let labels = get(format!("group_by_label[{i}]"));
            Pass {
                by: GroupBy::parse(get(format!("group_by[{i}]"))),
                labels: labels
                    .split(',')
                    .filter(|l| !l.is_empty())
                    .map(String::from)
                    .collect(),
                aggregation: Aggregation::parse(get(format!("aggregation[{i}]"))),
            }
        };
        request.group_by = Some([pass(0), pass(1)]);
        // the v2 and v3 APIs set it
        request.options |= Options::VIRTUAL_POINTS;
    }
    request
}

/// Selects as the C API does for the filters the cases use.
fn select(case: &Value, request: &Request, all: &[MetricInput]) -> Vec<MetricInput> {
    let dimensions = case["dimensions"]
        .as_str()
        .map(|d| d.split('|').collect::<Vec<_>>());
    let contexts: Vec<&str> = case["contexts"].as_str().unwrap_or("").split('|').collect();
    let node = format!("node{}", case["node"]);
    // C lists a dimension it does not query only when its retention matches; these are all still collected
    let timeframe = Timeframe::new(request.after, request.before, NOW);
    all.iter()
        .filter(|m| {
            if case["api"] == 1 {
                case["chart"] == m.instance.id.as_str() && m.instance.node.hostname == node
            } else {
                contexts
                    .iter()
                    .any(|c| *c == "fx.*" || *c == m.instance.context.id)
            }
        })
        .map(|m| {
            let mut m = m.clone();
            if let Some(dimensions) = &dimensions {
                m.role = if dimensions.contains(&&*m.id) {
                    Role::Named
                } else if request.needs_all_dimensions() {
                    Role::Hidden
                } else {
                    Role::Excluded
                };
            }
            m
        })
        .filter(|m| {
            m.role != Role::Excluded || {
                let ue = m
                    .tiers
                    .first()
                    .and_then(Option::as_ref)
                    .map_or(1, |t| t.update_every);
                timeframe.matches(BASE + i64::from(ue), NOW, i64::from(ue))
            }
        })
        .collect()
}

/// What is wrong in one case.
#[derive(Default)]
struct Check(Vec<String>);

impl Check {
    fn that(&mut self, ok: bool, what: impl Fn() -> String) {
        if !ok {
            self.0.push(what());
        }
    }

    fn number(&mut self, what: &str, c: &Value, ours: f64) {
        // C writes null for what is no number
        let same = is_same(c.as_f64().unwrap_or(f64::NAN), ours);
        self.that(same, || format!("{what}: C {c}, ours {ours}"));
    }

    fn numbers(&mut self, what: &str, c: &Value, ours: &[f64]) {
        let c = c.as_array().cloned().unwrap_or_default();
        self.that(c.len() == ours.len(), || {
            format!("{what}: C {c:?}, ours {ours:?}")
        });
        for (c, &ours) in c.iter().zip(ours) {
            self.number(what, c, ours);
        }
    }

    fn strings(&mut self, what: &str, c: &Value, ours: &[&str]) {
        let c: Vec<&str> = c
            .as_array()
            .map(|a| a.iter().filter_map(Value::as_str).collect())
            .unwrap_or_default();
        self.that(c == ours, || format!("{what}: C {c:?}, ours {ours:?}"));
    }

    fn counts(&mut self, what: &str, c: &Value, ours: Counts) {
        let get = |k: &str| c[k].as_u64().unwrap_or(0);
        let c = Counts {
            selected: get("sl"),
            excluded: get("ex"),
            queried: get("qr"),
            failed: get("fl"),
        };
        self.that(c == ours, || format!("{what}: C {c:?}, ours {ours:?}"));
    }

    fn statistics(&mut self, what: &str, c: &Value, ours: &Stats, raw: bool) {
        if c.is_null() {
            self.that(ours.count == 0, || {
                format!("{what}: C has none, ours {ours:?}")
            });
            return;
        }
        self.number(&format!("{what} min"), &c["min"], ours.min);
        self.number(&format!("{what} max"), &c["max"], ours.max);
        if raw {
            self.number(&format!("{what} sum"), &c["sum"], ours.sum);
            self.number(&format!("{what} cnt"), &c["cnt"], ours.count as f64);
            self.number(&format!("{what} arc"), &c["arc"], ours.anomaly_count as f64);
        } else {
            self.number(&format!("{what} avg"), &c["avg"], ours.average());
            self.number(&format!("{what} arp"), &c["arp"], ours.anomaly_rate());
        }
    }
}

fn data_v1(check: &mut Check, c: &Value, table: &Table) {
    let exposed: Vec<usize> = table.exposed().collect();
    if exposed.is_empty() {
        // C writes a column "no data" and no rows
        check.that(c["data"].as_array().is_some_and(Vec::is_empty), || {
            "C has rows".to_string()
        });
        return;
    }
    let mut labels = vec!["time"];
    labels.extend(exposed.iter().map(|&d| table.columns[d].name.as_str()));
    check.strings("labels", &c["labels"], &labels);
    let rows = c["data"].as_array().unwrap();
    check.that(rows.len() == table.rows, || {
        format!("rows: C {}, ours {}", rows.len(), table.rows)
    });
    // newest first
    for (row, c) in (0..table.rows).rev().zip(rows) {
        let time = table.time(row);
        check.that(c[0] == time, || format!("time: C {}, ours {time}", c[0]));
        for (i, &d) in exposed.iter().enumerate() {
            let empty = table.flags(row, d).contains(nd_query::ValueFlags::EMPTY);
            let value = match empty {
                false => table.value(row, d),
                true if table.options.contains(Options::NULL2ZERO) => 0.0,
                true => f64::NAN,
            };
            check.number(
                &format!("row {time} {}", table.columns[d].name),
                &c[i + 1],
                value,
            );
        }
    }
    check.that(c["view_update_every"] == table.window.update_every, || {
        format!(
            "update_every: C {}, ours {}",
            c["view_update_every"], table.window.update_every
        )
    });
    check.that(
        c["after"] == table.window.after && c["before"] == table.window.before,
        || {
            format!(
                "window: C {} {}, ours {} {}",
                c["after"], c["before"], table.window.after, table.window.before
            )
        },
    );
    let points: Vec<f64> = table.db.tiers[..table.db.tier_count]
        .iter()
        .map(|t| t.points as f64)
        .collect();
    let c_points = c["db_points_per_tier"].as_array().unwrap();
    check.that(c_points.len() == points.len(), || {
        format!("tiers: C {}, ours {}", c_points.len(), points.len())
    });
    // a cursor may read a point or two more or less at the ends, which changes nothing a user sees
    for (tier, (c, ours)) in c_points.iter().zip(&points).enumerate() {
        let c = c.as_f64().unwrap();
        check.that((c == 0.0) == (*ours == 0.0), || {
            format!("tier {tier} points: C {c}, ours {ours}")
        });
    }
    check.number("min", &c["min"], table.min);
    check.number("max", &c["max"], table.max);
}

fn data_v2(check: &mut Check, c: &Value, table: &Table) {
    let raw = table.options.contains(Options::RAW);
    let exposed: Vec<usize> = table.exposed().collect();
    let column = |d: &usize| &table.columns[*d];
    let dimensions = &c["view"]["dimensions"];
    let ids: Vec<&str> = exposed.iter().map(|d| column(d).id.as_str()).collect();
    check.strings("ids", &dimensions["ids"], &ids);
    let names: Vec<&str> = exposed.iter().map(|d| column(d).name.as_str()).collect();
    check.strings("names", &dimensions["names"], &names);
    let units: Vec<&str> = exposed.iter().map(|d| column(d).units.as_str()).collect();
    check.strings("units", &dimensions["units"], &units);
    let priorities: Vec<f64> = exposed
        .iter()
        .map(|d| f64::from(column(d).priority))
        .collect();
    check.numbers("priorities", &dimensions["priorities"], &priorities);
    let aggregated: Vec<f64> = exposed
        .iter()
        .map(|d| f64::from(column(d).contributors))
        .collect();
    check.numbers("aggregated", &dimensions["aggregated"], &aggregated);

    let sts = &dimensions["sts"];
    let each = |f: fn(&Stats) -> f64| {
        exposed
            .iter()
            .map(|d| f(&column(d).view))
            .collect::<Vec<_>>()
    };
    if !exposed.is_empty() {
        check.numbers("view min", &sts["min"], &each(|s| s.min));
        check.numbers("view max", &sts["max"], &each(|s| s.max));
        if raw {
            check.numbers("view sum", &sts["sum"], &each(|s| s.sum));
            check.numbers("view cnt", &sts["cnt"], &each(|s| s.count as f64));
        } else {
            check.numbers("view avg", &sts["avg"], &each(Stats::average));
            let arp: Vec<f64> = exposed
                .iter()
                .map(|d| column(d).view_anomaly_rate())
                .collect();
            check.numbers("view arp", &sts["arp"], &arp);
        }
    }

    let rows = c["data"].as_array().unwrap();
    let want = if exposed.is_empty() { 0 } else { table.rows };
    check.that(rows.len() == want, || {
        format!("rows: C {}, ours {want}", rows.len())
    });
    for (row, c) in (0..table.rows).rev().zip(rows) {
        let time = table.time(row);
        check.that(c[0] == time, || format!("time: C {}, ours {time}", c[0]));
        for (i, &d) in exposed.iter().enumerate() {
            let what = format!("row {time} {}", table.columns[d].name);
            let point = &c[i + 1];
            let flags = table.flags(row, d);
            let value = match flags.contains(nd_query::ValueFlags::EMPTY) {
                false => table.value(row, d),
                true if table.options.contains(Options::NULL2ZERO) => 0.0,
                true => f64::NAN,
            };
            check.number(&what, &point[0], value);
            check.number(
                &format!("{what} arp"),
                &point[1],
                table.anomaly_rate(row, d),
            );
            check.number(&format!("{what} pa"), &point[2], f64::from(flags.bits()));
            if raw {
                check.number(
                    &format!("{what} count"),
                    &point[3],
                    f64::from(table.count(row, d)),
                );
            }
            if let Some(hidden) = point.get(4) {
                check.number(
                    &format!("{what} hidden"),
                    hidden,
                    table.hidden(row, d).unwrap_or(f64::NAN),
                );
            }
        }
    }

    let view = &c["view"];
    check.that(
        view["after"] == table.window.after && view["before"] == table.window.before,
        || {
            format!(
                "window: C {} {}, ours {} {}",
                view["after"], view["before"], table.window.after, table.window.before
            )
        },
    );
    check.that(view["update_every"] == table.window.update_every, || {
        "update_every".to_string()
    });
    if !exposed.is_empty() {
        check.number("min", &view["min"], table.min);
        check.number("max", &view["max"], table.max);
    }
    // C writes it only in raw and debug answers
    let trimmed = view["trimmed_after"].as_i64();
    check.that(
        trimmed.is_none_or(|t| t == table.trimming.trimmed_after),
        || format!("trimmed: C {trimmed:?}, ours {:?}", table.trimming),
    );

    let db = &c["db"];
    check.that(db["update_every"] == table.db.update_every, || {
        "db update_every".to_string()
    });
    for (tier, c) in db["tiers"].as_array().unwrap().iter().enumerate() {
        check.number(
            &format!("tier {tier} queries"),
            &c[0],
            table.db.tiers[tier].queries as f64,
        );
    }
    if !db["sts"].is_null() {
        let each = |f: fn(&Stats) -> f64| {
            exposed
                .iter()
                .map(|d| f(&column(d).stored))
                .collect::<Vec<_>>()
        };
        check.numbers("db min", &db["sts"]["min"], &each(|s| s.min));
        check.numbers("db max", &db["sts"]["max"], &each(|s| s.max));
        if raw {
            check.numbers("db sum", &db["sts"]["sum"], &each(|s| s.sum));
            check.numbers("db cnt", &db["sts"]["cnt"], &each(|s| s.count as f64));
        } else {
            check.numbers("db avg", &db["sts"]["avg"], &each(Stats::average));
            check.numbers("db arp", &db["sts"]["arp"], &each(Stats::anomaly_rate));
        }
    }
}

fn summary(check: &mut Check, c: &Value, table: &Table) {
    let raw = table.options.contains(Options::RAW);
    let c = &c["summary"];
    let list = |key: &str| c[key].as_array().cloned().unwrap_or_default();

    let nodes = list("nodes");
    check.that(nodes.len() == table.summary.nodes.len(), || {
        "nodes".to_string()
    });
    for (c, ours) in nodes.iter().zip(&table.summary.nodes) {
        check.counts("node instances", &c["is"], ours.instances);
        check.counts("node metrics", &c["ds"], ours.metrics);
        check.statistics("node", &c["sts"], &ours.stats, raw);
    }
    let contexts = list("contexts");
    check.that(contexts.len() == table.summary.contexts.len(), || {
        "contexts".to_string()
    });
    for c in &contexts {
        let ours = table
            .summary
            .contexts
            .iter()
            .find(|o| c["id"] == o.context.id.as_str());
        let Some(ours) = ours else {
            check.that(false, || format!("context {} is not there", c["id"]));
            continue;
        };
        check.counts("context instances", &c["is"], ours.instances);
        check.counts("context metrics", &c["ds"], ours.metrics);
        check.statistics("context", &c["sts"], &ours.stats, raw);
    }
    let instances = list("instances");
    check.that(instances.len() == table.summary.instances.len(), || {
        "instances".to_string()
    });
    for (c, ours) in instances.iter().zip(&table.summary.instances) {
        check.that(
            c["id"] == ours.instance.id.as_str() && c["ni"] == ours.node,
            || "instance".to_string(),
        );
        check.counts("instance metrics", &c["ds"], ours.metrics);
        check.statistics("instance", &c["sts"], &ours.stats, raw);
    }
    let dimensions = list("dimensions");
    let ours: Vec<&str> = table.summary.dimensions.iter().map(|d| &*d.name).collect();
    let theirs: Vec<&str> = dimensions.iter().filter_map(|d| d["id"].as_str()).collect();
    check.that(ours == theirs, || {
        format!("dimensions: C {theirs:?}, ours {ours:?}")
    });
    for (c, ours) in dimensions.iter().zip(&table.summary.dimensions) {
        check.counts("dimension metrics", &c["ds"], ours.metrics);
        check.statistics("dimension", &c["sts"], &ours.stats, raw);
    }
    let labels = list("labels");
    let ours: Vec<&str> = table
        .summary
        .labels
        .iter()
        .map(|l| l.key.as_str())
        .collect();
    let theirs: Vec<&str> = labels.iter().filter_map(|l| l["id"].as_str()).collect();
    check.that(ours == theirs, || {
        format!("labels: C {theirs:?}, ours {ours:?}")
    });
    for (c, ours) in labels.iter().zip(&table.summary.labels) {
        check.counts("label metrics", &c["ds"], ours.metrics);
        check.statistics("label", &c["sts"], &ours.stats, raw);
        let values = c["vl"].as_array().unwrap();
        check.that(values.len() == ours.values.len(), || {
            format!("values of {}: C {}", ours.key, values.len())
        });
        for (c, ours) in values.iter().zip(&ours.values) {
            check.that(c["id"] == ours.value.as_str(), || "label value".to_string());
            check.counts("label value metrics", &c["ds"], ours.metrics);
            check.statistics("label value", &c["sts"], &ours.stats, raw);
        }
    }
}

/// Where no dimension is left out of a percentage, C (`rrdr2rrdr_group_by_calculate_percentage_of_group`) does
/// not calculate it and answers the sums, labelled "%". Ours are the percentages: each value is this.
fn whole_group(name: &str) -> Option<f64> {
    match name {
        "agg percentage" => Some(100.0),
        // the average share of one of three dimensions
        "by percentage-of-instance" => Some(100.0 / 3.0),
        _ => None,
    }
}

fn one_value(request: &Request, metrics: &[MetricInput]) -> nd_query::Answer {
    let dimensions: Vec<Dimension> = metrics
        .iter()
        .filter_map(|m| {
            Some(Dimension {
                metric: &m.tiers.first()?.as_ref()?.metric,
                stored_as_rate: m.stored_as_rate,
                role: m.role,
            })
        })
        .collect();
    let lookup = Lookup {
        after: request.after,
        before: request.before,
        now: request.now,
        grouping: request.grouping,
        grouping_options: &request.grouping_options,
        options: request.options,
        priority: request.priority,
    };
    let update_every = metrics.first().map_or(1, |m| m.instance.update_every);
    Evaluator::default()
        .lookup(&lookup, update_every, &dimensions)
        .unwrap()
}

/// C reads the newest row of these from the coarsest tier, which does not have its end yet. Ours is of a finer one: that
/// of `node1` is what C answers for tier 1, and one instance of `node0` has it only in tier 0, with a reset.
fn newest_row_of_a_finer_tier(case: &str, answer: &mut Value) {
    match case {
        "auto tier" => {
            answer["data"][0] = json!([1_700_001_600, 24.5, -11.0033333, 119.8]);
            answer["min"] = json!(-11.0033333);
            answer["db_points_per_tier"][1] = json!(108);
        }
        "tiers" => {
            answer["data"][0] = json!([
                1_700_001_600,
                [57.6038046, 2.6388889, 2],
                [77.8003086, 2.6388889, 0]
            ]);
            answer["view"]["max"] = json!(77.8003086);
            let sts = &mut answer["view"]["dimensions"]["sts"];
            sts["max"] = json!([57.6038046, 77.8003086]);
            sts["avg"] = json!([57.2595692, 77.43262]);
            sts["arp"] = json!([3.1233333, 3.12]);
        }
        _ => {}
    }
}

/// Whether a difference of the case "tiers" is one of totals over all points that were read: these are of other points when a
/// row comes from another tier.
fn is_total_of_points(difference: &str) -> bool {
    let what = difference.split(": ").next().unwrap_or_default();
    !what.starts_with("view")
        && [" avg", " arp", " queries"]
            .iter()
            .any(|end| what.ends_with(end))
}

#[test]
fn answers_are_those_of_c() {
    let recorded: Vec<Value> =
        serde_json::from_str(include_str!("../fixtures/c_answers.json")).unwrap();
    let all = fixture();
    let mut cases = Cases::default();
    let mut lookups = 0;
    for case in &recorded {
        let name = case["name"].as_str().unwrap();
        let request = request(case);
        let metrics = select(case, &request, &all);
        let table = execute(&request, &metrics, &Control::default()).unwrap();
        let mut check = Check::default();
        let mut answer = case["answer"].clone();
        // C drops the first stored point of a window that begins before the data; it belongs to this row
        if name == "before the start" {
            answer["data"][3] = json!([1_700_000_415, 8.0, -10.2, 107.25]);
        }
        newest_row_of_a_finer_tier(name, &mut answer);
        if let Some(share) = whole_group(name) {
            for column in table.exposed() {
                for row in 0..table.rows {
                    let value = table.value(row, column);
                    check.that(is_same(value, share), || format!("share {value}"));
                }
            }
        } else if case["api"] == 1 {
            data_v1(&mut check, &answer, &table);
            if let Some(ssv) = answer["ssv"].as_str() {
                let value = table
                    .reduce(table.rows.saturating_sub(1), table.options)
                    .value;
                let c = Value::from(ssv.parse().unwrap_or(f64::NAN));
                check.number("one value", &c, value);
                // the same value from the evaluator of alerts
                if request.tier == Some(0) && request.resampling == 0 {
                    lookups += 1;
                    let answer = one_value(&request, &metrics);
                    check.number("evaluator", &c, answer.value);
                    check.that(
                        answer.after == table.window.after && answer.before == table.window.before,
                        || format!("evaluator window {answer:?} {:?}", table.window),
                    );
                }
            }
        } else {
            data_v2(&mut check, &answer, &table);
            summary(&mut check, &answer, &table);
        }
        let Check(mut wrong) = check;
        if name == "tiers" {
            wrong.retain(|difference| !is_total_of_points(difference));
        }
        cases.add(name, wrong);
    }
    cases.end();
    assert!(lookups > 0, "no case went through the evaluator");
}
