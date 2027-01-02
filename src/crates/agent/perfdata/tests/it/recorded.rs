// SPDX-License-Identifier: GPL-3.0-or-later

//! What real machines gave. A recording in `tests/fixtures/` is `NAME.json`, two data blocks as the registry gave them,
//! and a table of names; the JSON names those three files and the objects. Names of computers and users must be replaced
//! in all of them before they are added.
//!
//! The JSON also has in `values` what `Get-Counter` showed: Microsoft's own arithmetic, to check ours. Those with 2 as
//! `sample`, read when the second block was, are compared. It reads a moment earlier, so values agree only roughly, and
//! single ones may not. A counter fails when more than half of its values differ, which is how a wrong type, width or
//! formula shows.

use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::Path;

use crate::blocks::*;
use nd_perfdata::{Block, CounterType, Formula, Names, Object as ReadObject, Row};
use serde_json::{Value, json};

/// Windows gives values of these objects under the wrong counters; see the head of the crate.
const NOT_COMPARABLE: [&str; 1] = ["SMB Server Shares"];

#[test]
fn recordings_agree_with_get_counter() {
    let folder = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
    let mut recordings = 0;
    for entry in fs::read_dir(&folder).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().is_none_or(|e| e != "json") {
            continue;
        }
        let recording: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        let file = |name: &Value| fs::read(folder.join(name.as_str().unwrap())).unwrap();
        let names = Names::parse(&file(&recording["names"]));
        assert!(names.is_english());
        let blocks = [0, 1].map(|i| file(&recording["samples"][i]));
        let wrong = differences(&recording, &names, &blocks);
        assert!(wrong.is_empty(), "{}: {wrong:#?}", path.display());
        recordings += 1;
    }
    assert!(recordings > 0, "no recording in {}", folder.display());
}

/// The rows of an object under the names that `Get-Counter` gives to instances: lower case, some characters
/// replaced, and `#1` behind the second of equal names. An object without instances has one row under "".
fn rows<'a>(object: &ReadObject<'a>) -> HashMap<String, Row<'a>> {
    let mut rows = HashMap::new();
    rows.extend(object.row().unwrap().map(|row| (String::new(), row)));
    let mut seen: HashMap<String, usize> = HashMap::new();
    for instance in object.instances() {
        let instance = instance.unwrap();
        let name = instance.name.to_string().to_lowercase();
        let name = name.replace('(', "[").replace(')', "]");
        let name = name.replace(['#', '/', '\\'], "_");
        let before = seen.entry(name.clone()).or_default();
        let key = match *before {
            0 => name,
            n => format!("{name}#{n}"),
        };
        *before += 1;
        rows.insert(key, instance.row);
    }
    rows
}

fn close(formula: Formula, ours: f64, theirs: f64) -> bool {
    let slack = match formula {
        Formula::Elapsed => return (ours - theirs).abs() <= 15.0,
        Formula::AverageTime => 0.005,
        Formula::QueueLength => 0.5,
        _ => 5.0,
    };
    (ours - theirs).abs() <= f64::max(slack, 0.25 * ours.abs().max(theirs.abs()))
}

/// The counters of a recording that are missing, of another type, or with values that differ.
fn differences(recording: &Value, names: &Names, blocks: &[Vec<u8>; 2]) -> Vec<String> {
    let [first, second] = blocks.each_ref().map(|bytes| Block::parse(bytes).unwrap());
    let mut wrong = Vec::new();
    for object_name in recording["objects"].as_array().unwrap() {
        let object_name = object_name.as_str().unwrap();
        // `\\host\object(instance)\counter`, or without the instance.
        let start = format!("\\{}", object_name.to_lowercase());
        let of_object = |value: &&Value| {
            let path = value["path"].as_str().unwrap().trim_start_matches('\\');
            path.find('\\')
                .and_then(|host| path[host..].strip_prefix(&start))
                .is_some_and(|rest| rest.starts_with(['(', '\\']))
                && value["sample"] == 2
                && value["status"] == 0
                && value["cooked"].is_number()
        };
        let values = recording["values"].as_array().unwrap();
        let values: Vec<_> = values.iter().filter(of_object).collect();
        if values.is_empty() || NOT_COMPARABLE.contains(&object_name) {
            continue;
        }

        let [before, now] = [first, second].map(|b| b.object(names, object_name).unwrap().unwrap());
        let (rows_before, rows_now) = (rows(&before), rows(&now));
        // For each counter: values compared, values that differ, the last of these.
        let mut tally: BTreeMap<&str, (usize, usize, String)> = BTreeMap::new();
        for value in values {
            let path = value["path"].as_str().unwrap();
            // Not from the field `instance`, which may lack the `#1` of equal names.
            let instance = path
                .split_once(&format!("{start}("))
                .and_then(|(_, rest)| rest.rsplit_once(")\\"))
                .map_or("", |(instance, _)| instance);
            let counter = now.counters().find(|c| {
                names
                    .name(c.name_number)
                    .is_some_and(|n| path.ends_with(&format!("\\{}", n.to_lowercase())))
                    && value["type"] == c.kind.0
            });
            let Some(counter) = counter else {
                wrong.push(format!("{path}: no counter of this name and type"));
                continue;
            };
            let Some(formula) = counter.kind.formula() else {
                continue;
            };
            let earlier = before
                .counters()
                .find(|c| c.name_number == counter.name_number)
                .and_then(|c| rows_before.get(instance)?.sample(&c));
            // Instances come and go between the readings; a counter without any value is told below.
            let ours = rows_now
                .get(instance)
                .and_then(|row| row.sample(&counter)?.value(earlier.as_ref()));
            let name = path.rsplit('\\').next().unwrap();
            let (compared, differing, example) = tally.entry(name).or_default();
            if let Some(ours) = ours {
                let theirs = value["cooked"].as_f64().unwrap();
                *compared += 1;
                if !close(formula, ours, theirs) {
                    *differing += 1;
                    *example = format!("{path}: ours {ours}, theirs {theirs}");
                }
            }
        }
        if tally.values().all(|t| t.0 == 0) {
            wrong.push(format!("{object_name}: nothing could be compared"));
        }
        for (compared, differing, example) in tally.into_values() {
            if differing * 2 > compared {
                wrong.push(format!("{differing} of {compared} differ, as {example}"));
            }
        }
    }
    wrong
}

/// The comparison itself, with two readings of two disks of one name, 10 seconds apart.
#[test]
fn the_comparison_accepts_close_values_only() {
    let blocks = [(100, 1_000i64), (1_100, 2_000)].map(|(reads, ticks)| {
        let disks = vec![
            instance("C:", words(&[reads])),
            instance("C:", words(&[2 * reads])),
        ];
        let mut bytes = block(&[Object::instanced(10, disks).counter(12, CounterType::COUNTER, 8)]);
        // The block's tick counter, 100 in a second.
        bytes[56..64].copy_from_slice(&ticks.to_le_bytes());
        bytes
    });
    let wrong = |instance: &str, kind: CounterType, cooked: f64| {
        let recording = json!({"objects": ["Disk"], "values": [{
            "sample": 2,
            "path": format!(r"\\host\disk({instance})\reads/sec"),
            "cooked": cooked,
            "type": kind.0,
            "status": 0,
        }]});
        differences(&recording, &names(), &blocks).len()
    };
    assert_eq!(wrong("c:", CounterType::COUNTER, 110.0), 0);
    assert_eq!(wrong("c:#1", CounterType::COUNTER, 200.0), 0);
    assert_eq!(wrong("c:", CounterType::COUNTER, 1_000.0), 1);
    assert!(wrong("c:", CounterType::BULK_COUNT, 100.0) > 0);
    assert_eq!(wrong("d:", CounterType::COUNTER, 100.0), 1);
}
