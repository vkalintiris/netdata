// SPDX-License-Identifier: GPL-3.0-or-later
// From netdata-alerts/src/place.rs at 5e09cda807. Changed: `Chart` is public, the daemon gives it; the series are indexed by [`Series`], so that the work for one alert
// does not grow with their number.
//! Where an alert is shown: the dashboard and Netdata Cloud want a node, a context and a chart for each. And when what an
//! alert watched is gone.
use crate::nodes::{HOST_ID, HOST_NAME, Named, Nodes};
use netdata_alert_rules::{
    file::Rule,
    query::{DIMENSION, Labels, Row},
};
use serde::{Deserialize, Serialize};
use std::{
    cell::RefCell,
    collections::{BTreeSet, HashMap, HashSet},
    ops::ControlFlow,
    rc::Rc,
};
use twox_hash::XxHash64;

/// Made when the alert appears, and the same as long as it lives: with the name of the rule, it is the identity of the alert
/// in Netdata Cloud.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub(crate) struct Place {
    /// The GUID of the node.
    pub(crate) node: String,
    pub(crate) context: String,
    /// The id of a chart, or a text that no chart has. Empty when all charts of the context on the node are meant.
    pub(crate) chart: String,
    pub(crate) chart_name: String,
}

/// The context of an alert that is not about a metric.
const NO_CONTEXT: &str = "netdata.alerts";
/// The chart of an alert that is about several nodes.
const NODES: &str = "nodes";
const LONGEST_CHART: usize = 200;

fn value<'a>(labels: &'a Labels, name: &str) -> Option<&'a str> {
    let label = labels.iter().find(|label| label.0 == name)?;
    Some(&label.1)
}

fn names_node(label: &(String, String)) -> bool {
    [HOST_ID, HOST_NAME].contains(&&*label.0)
}

fn is_dimension(label: &(String, String)) -> bool {
    DIMENSION.contains(&&*label.0)
}

/// The labels that come from the query, not from the rule.
fn of_query<'a>(
    rule: &'a Rule,
    labels: &'a Labels,
) -> impl Iterator<Item = &'a (String, String)> + Clone {
    labels
        .iter()
        .filter(|label| label.0 != "alertname" && rule.labels.iter().all(|own| own.0 != label.0))
}

/// The series of the selectors of one rule in one run, to be found by their labels without a look at all of them.
pub(crate) struct Series {
    parts: Vec<Rc<Vec<Row>>>,
    /// The names of labels that any series has.
    names: HashSet<String>,
    /// The first context of any series.
    context: Option<String>,
    /// For each list of label names that was asked for: the values -> the series that have them.
    indexes: RefCell<HashMap<Vec<String>, Rc<Index>>>,
}

/// Values of labels -> (part, row).
type Index = HashMap<Vec<String>, Vec<(usize, usize)>>;

impl Series {
    pub(crate) fn new(parts: Vec<Rc<Vec<Row>>>) -> Self {
        let rows = || parts.iter().flat_map(|part| part.iter());
        let mut names = HashSet::new();
        for (name, _) in rows().flat_map(|row| &row.labels) {
            if !names.contains(name) {
                names.insert(name.clone());
            }
        }
        let context = rows().find_map(|row| value(&row.labels, "netdata_context"));
        Self {
            context: context.map(str::to_owned),
            names,
            parts,
            indexes: RefCell::default(),
        }
    }

    fn rows(&self) -> impl Iterator<Item = &Row> {
        self.parts.iter().flat_map(|part| part.iter())
    }

    fn is_empty(&self) -> bool {
        self.parts.iter().all(|part| part.is_empty())
    }

    /// Gives each series that has all of `labels` to `visit`, in their order, until it breaks.
    fn find(&self, labels: &[(&str, &str)], mut visit: impl FnMut(&Row) -> ControlFlow<()>) {
        if labels.is_empty() {
            let _ = self.rows().try_for_each(visit);
            return;
        }
        let names: Vec<String> = labels.iter().map(|label| label.0.to_owned()).collect();
        let index = self.indexes.borrow().get(&names).cloned();
        let index = index.unwrap_or_else(|| {
            let index = Rc::new(self.index(&names));
            self.indexes.borrow_mut().insert(names, index.clone());
            index
        });
        let values: Vec<String> = labels.iter().map(|label| label.1.to_owned()).collect();
        for &(part, row) in index.get(&values).into_iter().flatten() {
            let row = self.parts.get(part).and_then(|part| part.get(row));
            if row.is_some_and(|row| visit(row).is_break()) {
                return;
            }
        }
    }

    fn index(&self, names: &[String]) -> Index {
        let mut index = Index::new();
        for (part, rows) in self.parts.iter().enumerate() {
            for (number, row) in rows.iter().enumerate() {
                let values = names.iter().map(|name| value(&row.labels, name));
                let values: Option<Vec<_>> = values.map(|one| one.map(str::to_owned)).collect();
                if let Some(values) = values {
                    index.entry(values).or_default().push((part, number));
                }
            }
        }
        index
    }
}

/// The next number to try for a text that several alerts of a rule have on a node, so that they are not counted through
/// again for each. (rule, node, text)
pub(crate) type Numbers = HashMap<(String, String, String), u64>;

fn pairs<'a>(labels: impl Iterator<Item = &'a (String, String)>) -> Vec<(&'a str, &'a str)> {
    labels.map(|(name, value)| (&**name, &**value)).collect()
}

/// `series`: those of the first selector of the rule. `is_used`: whether another alert with the name of the rule has this
/// chart on this node; what is used MUST stay so while `numbers` is used again.
pub(crate) fn place(
    rule: &Rule,
    labels: &Labels,
    series: &Series,
    nodes: &Nodes,
    is_used: impl Fn(&str, &str) -> bool,
    numbers: &mut Numbers,
) -> Place {
    let named = nodes.named(labels);
    let is_one_node = matches!(named, Named::Node(_)) || nodes.is_only_one();
    let node = match named {
        Named::Node(node) => node,
        _ => nodes.own(),
    };
    let mut context = None;
    series.find(&[(HOST_ID, &node.guid)], |row| {
        context = value(&row.labels, "netdata_context").map(str::to_owned);
        match context {
            Some(_) => ControlFlow::Break(()),
            None => ControlFlow::Continue(()),
        }
    });
    let context = context.or_else(|| series.context.clone());
    let context = context.as_deref().unwrap_or(NO_CONTEXT);

    // A dimension that the query names is the same in all alerts.
    let skips_dimension = rule.query.names_dimension();
    let own = of_query(rule, labels)
        .filter(|label| !names_node(label) && !(skips_dimension && is_dimension(label)));
    let mut charts = BTreeSet::new();
    if is_one_node {
        let mut wanted = vec![(HOST_ID, &*node.guid)];
        wanted.extend(pairs(own.clone()));
        series.find(&wanted, |row| {
            if let Some(id) = value(&row.labels, "netdata_chart_id") {
                let name = value(&row.labels, "netdata_chart_name").unwrap_or(id);
                charts.insert((id.to_owned(), name.to_owned()));
            }
            // two are as good as more
            match charts.len() {
                0 | 1 => ControlFlow::Continue(()),
                _ => ControlFlow::Break(()),
            }
        });
    }

    let mut candidates = Vec::new();
    if let Some((id, name)) = charts.first().filter(|_| charts.len() == 1) {
        // Two alerts for dimensions of one chart need two names.
        let end = match own.clone().find(|label| is_dimension(label)) {
            Some((_, dimension)) => format!(":{dimension}"),
            None => String::new(),
        };
        candidates.push((text(&format!("{id}{end}")), text(&format!("{name}{end}"))));
    }
    let written = |labels: &mut dyn Iterator<Item = &(String, String)>| {
        let labels: Vec<_> = labels
            .map(|(name, value)| format!("{name}={value}"))
            .collect();
        text(&labels.join(","))
    };
    let own_text = written(&mut own.clone());
    candidates.push(match (own_text.is_empty(), is_one_node) {
        (false, _) => (own_text.clone(), own_text),
        (true, true) => (String::new(), context.to_owned()),
        (true, false) => (NODES.to_owned(), NODES.to_owned()),
    });
    // Two rules can have one name, and tell by a label such as `severity` which is which.
    let all = labels
        .iter()
        .filter(|label| label.0 != "alertname" && !names_node(label));
    let all_text = written(&mut all.into_iter());
    candidates.push((all_text.clone(), all_text.clone()));
    let free = |(chart, _): &(String, String)| !is_used(&node.guid, chart);
    let found = candidates.into_iter().find(free);
    let (chart, chart_name) = found.unwrap_or_else(|| {
        let key = (rule.name.clone(), node.guid.clone(), all_text.clone());
        let next = numbers.entry(key).or_insert(2);
        loop {
            let text = format!("{all_text}#{next}");
            *next += 1;
            let numbered = (text.clone(), text);
            if free(&numbered) {
                break numbered;
            }
        }
    });
    Place {
        node: node.guid.clone(),
        context: context.to_owned(),
        chart,
        chart_name,
    }
}

/// The dashboard takes the text for a pattern, where some letters have a meaning, and Netdata Cloud has it in an index. A text
/// that changes for this gets a hash, so that two different ones stay different.
fn text(wanted: &str) -> String {
    let mut text: String = wanted
        .chars()
        .map(|letter| match letter {
            '|' | '*' | '!' => '_',
            letter if letter.is_control() => '_',
            letter => letter,
        })
        .collect();
    text.truncate(text.floor_char_boundary(LONGEST_CHART));
    if text != wanted {
        let hash = XxHash64::oneshot(0, wanted.as_bytes());
        text = format!("{text}~{hash:016x}");
    }
    text
}

/// What the Agent says of a chart.
#[derive(Clone, Copy, Debug)]
pub struct Chart {
    /// The collector does not send it any more.
    pub is_obsolete: bool,
    /// How often it is collected.
    pub every_ms: i64,
    /// When it was last collected.
    pub last_ms: i64,
}

/// For how long a chart must be gone, and its node there. A collector that starts again and a node that connects again mark
/// their charts as gone too, for some seconds.
const GONE_MS: i64 = 5 * 60_000;
/// How far back the series are looked for that an alert watched.
pub(crate) const LOOK_BACK: &str = "1h";
const LOOK_BACK_MS: i64 = 60 * 60_000;

/// Whether what the alert watched was taken away, so that its data will not come back. `series`: those of all selectors
/// of the rule that had data within [`LOOK_BACK`]. `chart`: what is known of a chart of a node, by their ids.
pub(crate) fn is_removed(
    rule: &Rule,
    labels: &Labels,
    series: &Series,
    nodes: &Nodes,
    time_ms: i64,
    chart: impl Fn(&str, &str) -> Option<Chart>,
) -> bool {
    let node = match nodes.named(labels) {
        // A moment after the start, not all nodes are known yet.
        Named::Gone => {
            let own = nodes.own().online_since_ms;
            return own.is_some_and(|since| time_ms - since >= GONE_MS);
        }
        Named::Node(node) => node,
        Named::Unclear | Named::Nobody => nodes.own(),
    };
    let Some(online_ms) = node.online_since_ms.map(|since| time_ms - since) else {
        return false;
    };
    if !node.has_health {
        return true;
    }
    if online_ms < GONE_MS {
        return false;
    }
    let own = of_query(rule, labels);
    if !own
        .clone()
        .all(|label| series.names.contains(label.0.as_str()))
    {
        // The query makes this label, or no other series is left to tell.
        return false;
    }
    let is_gone = |row: &Row| {
        let ids = (
            value(&row.labels, HOST_ID),
            value(&row.labels, "netdata_chart_id"),
        );
        let (Some(node), Some(id)) = ids else {
            return false;
        };
        // One that the Agent does not know any more was marked as gone long ago.
        chart(node, id).is_none_or(|chart| {
            chart.is_obsolete && time_ms - chart.last_ms > GONE_MS.max(3 * chart.every_ms)
        })
    };
    let (mut is_watched, mut all_gone) = (false, true);
    series.find(&pairs(own), |row| {
        is_watched = true;
        all_gone = is_gone(row);
        match all_gone {
            true => ControlFlow::Continue(()),
            false => ControlFlow::Break(()),
        }
    });
    if !is_watched {
        return !series.is_empty() && online_ms > LOOK_BACK_MS;
    }
    all_gone
}

#[cfg(test)]
mod tests {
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

    /// The processor time, in microseconds, to place `count` alerts over as many series and to ask of each whether it was
    /// removed.
    #[cfg(unix)]
    fn time_of(count: usize) -> u64 {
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
        let used = || {
            let (user, system) = nd_sys::thread_processor_time().unwrap();
            user + system
        };
        let start = used();
        let mut numbers = Numbers::new();
        for mount in &mounts {
            let own = labels(&[(HOST_ID, "n1"), ("mount_point", mount)]);
            let place = place(&rule, &own, &found, &nodes, |_, _| false, &mut numbers);
            assert_eq!(place.chart, format!("disk.{mount}"));
            assert!(!is_removed(&rule, &own, &found, &nodes, MINUTE * 10, alive));
        }
        used() - start
    }

    /// In processor time, which a busy machine does not stretch. Windows counts it in steps that are too long.
    #[cfg(unix)]
    #[test]
    fn the_time_grows_with_the_alerts_not_with_their_square() {
        let (small, large) = (time_of(2000), time_of(16_000));
        // 8 times as many: about 8 times as long, and 64 times when it grows with the square
        assert!(large < 24 * small, "{small} us -> {large} us");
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
}
