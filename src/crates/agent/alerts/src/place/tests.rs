// SPDX-License-Identifier: GPL-3.0-or-later
//! The chart, the disk and the number of an alert, and the time to find them.

use super::*;
use crate::nodes::Node;
use netdata_alert_rules::file;

fn rule(expr: &str, labels: &str) -> Rule {
    let text = format!(
        "groups: [{{name: g, rules: [{{alert: a, expr: '{expr}', labels: {{{labels}}}}}]}}]"
    );
    let mut file = file::parse(&text, Default::default()).expect("a correct rule");
    file.groups.remove(0).rules.remove(0)
}

fn labels(texts: &[(&str, &str)]) -> Labels {
    let mut labels: Labels = texts
        .iter()
        .map(|(name, value)| ((*name).into(), (*value).into()))
        .collect();
    labels.push(("alertname".into(), "a".into()));
    labels.sort();
    labels
}

fn series(node: &str, chart: &str, dimension: &str, rest: &[(&str, &str)]) -> Row {
    let mut texts = vec![
        (HOST_ID, node),
        ("netdata_context", "disk.space"),
        ("netdata_chart_id", chart),
        ("netdata_chart_name", chart),
        ("netdata_dimension_id", dimension),
        ("netdata_dimension_name", dimension),
    ];
    let name = format!("name-of-{node}");
    texts.push((HOST_NAME, &name));
    texts.extend(rest);
    Row {
        labels: labels(&texts),
        value: 1.0,
    }
}

fn node(guid: &str) -> Node {
    Node {
        guid: guid.into(),
        name: format!("name-of-{guid}"),
        has_health: true,
        runs: true,
        online_since_ms: Some(0),
        is_in_cloud: false,
    }
}

fn nodes(guids: &[&str]) -> Nodes {
    Nodes::new(guids.iter().map(|guid| node(guid)).collect())
}

fn disks() -> Vec<Row> {
    ["n1", "n2"]
        .into_iter()
        .flat_map(|node| {
            ["/", "/data"].map(|mount| {
                series(
                    node,
                    &format!("disk.{mount}"),
                    "used",
                    &[("mount_point", mount)],
                )
            })
        })
        .collect()
}

fn found(rows: &[Row]) -> Series {
    Series::new(vec![Rc::new(rows.to_vec())])
}

fn placed(
    rule: &Rule,
    labels: &Labels,
    rows: &[Row],
    nodes: &Nodes,
    is_used: impl Fn(&str, &str) -> bool,
) -> Place {
    place(
        rule,
        labels,
        &found(rows),
        nodes,
        is_used,
        &mut Numbers::new(),
    )
}

const DISK: &str = "sum by (netdata_host_id, mount_point) (disk_space)";

fn chart_of(expr: &str, texts: &[(&str, &str)], nodes: &Nodes) -> (String, String, String) {
    let place = placed(&rule(expr, ""), &labels(texts), &disks(), nodes, |_, _| {
        false
    });
    (place.node, place.chart, place.chart_name)
}

fn texts(node: &str, chart: &str, name: &str) -> (String, String, String) {
    (node.into(), chart.into(), name.into())
}

#[test]
fn an_alert_is_shown_with_its_chart() {
    let both = nodes(&["n1", "n2"]);
    let disk = [(HOST_ID, "n2"), ("mount_point", "/data")];
    assert_eq!(
        chart_of(DISK, &disk, &both),
        texts("n2", "disk./data", "disk./data")
    );
    let by_name = [(HOST_NAME, "name-of-n2"), ("mount_point", "/data")];
    assert_eq!(
        chart_of(DISK, &by_name, &both),
        texts("n2", "disk./data", "disk./data")
    );
    // All disks of a node.
    assert_eq!(
        chart_of("sum(disk_space)", &[(HOST_ID, "n2")], &both),
        texts("n2", "", "disk.space")
    );
    // All nodes, or those with this disk.
    assert_eq!(
        chart_of("sum(disk_space)", &[], &both),
        texts("n1", "nodes", "nodes")
    );
    assert_eq!(
        chart_of("sum(disk_space)", &[("mount_point", "/")], &both),
        texts("n1", "mount_point=/", "mount_point=/")
    );
    // Without other nodes, the only one is meant.
    let one = nodes(&["n1"]);
    assert_eq!(
        chart_of("sum(disk_space)", &[("mount_point", "/")], &one),
        texts("n1", "disk./", "disk./")
    );
    // A label that no chart has.
    let made = [(HOST_ID, "n1"), ("team", "a|b")];
    let (_, chart, name) = chart_of(DISK, &made, &both);
    assert!(chart.starts_with("team=a_b~") && chart == name, "{chart}");
}

#[test]
fn a_dimension_belongs_to_the_chart() {
    let one = nodes(&["n1", "n2"]);
    let mut raw = disks()[1].labels.clone();
    raw.retain(|label| label.0 != "alertname");
    let raw: Vec<_> = raw
        .iter()
        .map(|(name, value)| (&**name, &**value))
        .collect();
    assert_eq!(
        chart_of("disk_space > 5", &raw, &one),
        texts("n1", "disk./data:used", "disk./data:used")
    );
    let named = "disk_space{netdata_dimension_id=\"used\"} > 5";
    assert_eq!(
        chart_of(named, &raw, &one),
        texts("n1", "disk./data", "disk./data")
    );
}

#[test]
fn two_alerts_with_one_name_have_two_places() {
    let severe = rule(DISK, "severity: critical");
    let own = labels(&[
        (HOST_ID, "n1"),
        ("mount_point", "/"),
        ("severity", "critical"),
    ]);
    let mut used: Vec<String> = Vec::new();
    for expected in [
        "disk./",
        "mount_point=/",
        "mount_point=/,severity=critical",
        "mount_point=/,severity=critical#2",
    ] {
        let place = placed(
            &severe,
            &own,
            &disks(),
            &nodes(&["n1", "n2"]),
            |node, chart| node == "n1" && used.iter().any(|used| used == chart),
        );
        assert_eq!(place.chart, expected);
        used.push(place.chart);
    }
}

#[test]
fn a_long_text_is_cut_and_stays_different() {
    let long = "ä".repeat(300);
    let (one, other) = (text(&long), text(&(long + "b")));
    assert!(one.len() <= LONGEST_CHART + 17 && one != other);
}

#[test]
fn a_rule_without_a_metric_has_a_place_too() {
    let place = placed(
        &rule("vector(1)", ""),
        &labels(&[]),
        &[],
        &nodes(&["n1"]),
        |_, _| false,
    );
    assert_eq!((&*place.context, &*place.chart), (NO_CONTEXT, ""));
}

const MINUTE: i64 = 60_000;

#[test]
fn a_disk_is_removed_when_its_chart_is_gone_for_minutes() {
    let own = labels(&[(HOST_ID, "n1"), ("mount_point", "/data")]);
    let ask = |rows: &[Row], nodes: &Nodes, minutes: i64, chart: Option<(bool, i64)>| {
        let chart = |node: &str, id: &str| {
            assert_eq!((node, id), ("n1", "disk./data"));
            let (is_obsolete, last) = chart?;
            Some(Chart {
                is_obsolete,
                every_ms: 1000,
                last_ms: last * MINUTE,
            })
        };
        let series = found(rows);
        is_removed(
            &rule(DISK, ""),
            &own,
            &series,
            nodes,
            minutes * MINUTE,
            chart,
        )
    };
    let (rows, both) = (disks(), nodes(&["n1", "n2"]));
    assert!(!ask(&rows, &both, 100, Some((false, 90))));
    assert!(!ask(&rows, &both, 100, Some((true, 97))));
    assert!(ask(&rows, &both, 100, Some((true, 94))));
    assert!(ask(&rows, &both, 100, None));
    // The node came back a moment ago.
    assert!(!ask(&rows, &both, 4, Some((true, -10))));
    // The Agent was started after the disk was gone.
    let others: Vec<_> = rows
        .iter()
        .filter(|row| !row.labels.contains(&("mount_point".into(), "/data".into())))
        .cloned()
        .collect();
    assert!(!ask(&others, &both, 59, None));
    assert!(ask(&others, &both, 61, None));
    // Nothing at all is there, so a collector is missing.
    assert!(!ask(&[], &both, 600, None));
    let state = |change: fn(&mut Node)| {
        let mut node = node("n1");
        change(&mut node);
        Nodes::new(vec![node])
    };
    let offline = state(|node| node.online_since_ms = None);
    assert!(!ask(&rows, &offline, 100, Some((true, 0))));
    let without_health = state(|node| node.has_health = false);
    assert!(ask(&rows, &without_health, 100, Some((false, 100))));
    assert!(ask(&rows, &nodes(&["n2"]), 100, None));
}

/// The processor time to place `count` alerts over as many series and to ask of each whether it was
/// removed.
#[cfg(unix)]
fn time_of(count: usize) -> std::time::Duration {
    let mounts: Vec<String> = (0..count).map(|number| format!("/{number}")).collect();
    let row = |mount: &String| {
        let chart = format!("disk.{mount}");
        series("n1", &chart, "used", &[("mount_point", mount)])
    };
    let found = found(&mounts.iter().map(row).collect::<Vec<_>>());
    let (rule, nodes) = (rule(DISK, ""), nodes(&["n1", "n2"]));
    let alive = |_: &str, _: &str| {
        Some(Chart {
            is_obsolete: false,
            every_ms: 1000,
            last_ms: 0,
        })
    };
    let mut numbers = Numbers::new();
    nd_test::processor_time(|| {
        for mount in &mounts {
            let own = labels(&[(HOST_ID, "n1"), ("mount_point", mount)]);
            let place = place(&rule, &own, &found, &nodes, |_, _| false, &mut numbers);
            assert_eq!(place.chart, format!("disk.{mount}"));
            assert!(!is_removed(&rule, &own, &found, &nodes, MINUTE * 10, alive));
        }
    })
}

#[cfg(unix)]
#[test]
fn the_time_grows_with_the_alerts_not_with_their_square() {
    let (small, large) = (time_of(2000), time_of(16_000));
    // 8 times as many: about 8 times as long, and 64 times when it grows with the square
    assert!(large < 24 * small, "{small:?} -> {large:?}");
}

#[test]
fn alerts_with_one_text_are_numbered_without_a_count_from_the_start() {
    let (rule, nodes) = (rule(DISK, ""), nodes(&["n1", "n2"]));
    let own = labels(&[("mount_point", "/")]);
    let found = found(&disks());
    let (mut used, mut numbers) = (std::collections::HashSet::new(), Numbers::new());
    let asked = std::cell::Cell::new(0);
    for _ in 0..1000 {
        let is_used = |_: &str, chart: &str| {
            asked.set(asked.get() + 1);
            used.contains(chart)
        };
        let chart = place(&rule, &own, &found, &nodes, is_used, &mut numbers).chart;
        assert!(used.insert(chart));
    }
    assert!(asked.get() < 5000, "{}", asked.get());
}

#[test]
fn a_label_that_the_query_makes_removes_nothing() {
    let own = labels(&[(HOST_ID, "n1"), ("team", "x")]);
    let asked = is_removed(
        &rule(DISK, ""),
        &own,
        &found(&disks()),
        &nodes(&["n1"]),
        600 * MINUTE,
        |_, _| None,
    );
    assert!(!asked);
}
