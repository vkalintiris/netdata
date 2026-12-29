// SPDX-License-Identifier: GPL-3.0-or-later
//! What an alert with levels does, situation by situation. Ordinary rules are compared with Prometheus instead, in
//! `tests/prometheus`.
use netdata_alert_rules::{
    engine::{Alert, Data, Engine, Message, Reason, Saved},
    file::{self, Rule},
    query::{Labels, Query, Row},
    settings::Level,
};
use std::collections::HashMap;

const RULE: &str = "
      - alert: disk
        expr: used
        warning: {above: 90, clear: 80}
        critical: {above: 98, clear: 90}
        for: 1m
        keep_firing_for: 15m
";

fn text(rules: &str) -> String {
    format!("groups:\n  - name: g\n    interval: 30s\n    rules:{rules}")
}

/// The disks and their values, for each query.
#[derive(Default)]
struct World {
    rows: HashMap<&'static str, Vec<(&'static str, f64)>>,
    removed: Vec<&'static str>,
    fails: bool,
}

fn labels(disk: &str) -> Labels {
    vec![("disk".into(), disk.into())]
}

impl Data for World {
    fn rows(&self, query: &Query, _: i64) -> Result<Vec<Row>, String> {
        if self.fails {
            return Err("no answer".into());
        }
        let rows = self.rows.get(&*query.text).into_iter().flatten();
        Ok(rows
            .map(|(disk, value)| Row {
                labels: labels(disk),
                value: *value,
            })
            .collect())
    }

    fn removed(&self, _: &Rule, labels: &Labels, _: i64) -> bool {
        labels
            .iter()
            .any(|label| label.0 == "disk" && self.removed.contains(&&*label.1))
    }
}

struct Story {
    world: World,
    engine: Engine,
    seconds: i64,
}

fn engine(rules: &str, saved: Saved) -> Result<Engine, String> {
    let file = file::parse(&text(rules), Default::default())
        .map_err(|problems| format!("{problems:?}"))?;
    Ok(Engine::new(
        vec![("f".into(), file)],
        Vec::new(),
        60_000,
        saved,
    ))
}

impl Story {
    fn new(rules: &str) -> Self {
        let engine = engine(rules, Saved::default()).expect("correct rules");
        Self {
            world: World::default(),
            engine,
            seconds: 0,
        }
    }

    /// The value of the disk `/` for so many seconds, or none. The messages, with their time in seconds.
    fn for_seconds(
        &mut self,
        seconds: i64,
        value: impl Into<Option<f64>>,
    ) -> Vec<(i64, Level, Level, Reason)> {
        self.world.rows.insert(
            "used",
            value.into().map(|value| ("/", value)).into_iter().collect(),
        );
        self.go(seconds)
            .iter()
            .map(|message| {
                (
                    message.time_ms / 1000,
                    message.from,
                    message.to,
                    message.reason,
                )
            })
            .collect()
    }

    fn go(&mut self, seconds: i64) -> Vec<Message> {
        let end = self.seconds + seconds;
        let mut messages = Vec::new();
        while self.seconds < end {
            messages.extend(self.engine.run(self.seconds * 1000, &self.world));
            self.seconds += 30;
        }
        messages
    }

    fn change(&mut self, rules: &str) {
        self.engine = engine(rules, self.engine.save()).expect("correct rules");
    }

    fn alert(&self) -> &Alert {
        let mut alerts = self
            .engine
            .alerts()
            .flat_map(|(_, alerts, _)| alerts.values());
        let alert = alerts.next().expect("an alert");
        assert!(alerts.next().is_none(), "one alert");
        alert
    }

    fn level(&self) -> Level {
        self.alert().shown()
    }

    /// Raised to warning at 60 seconds. The next evaluation is at 120.
    fn raised(rules: &str) -> Self {
        let mut story = Self::new(rules);
        assert_eq!(
            story.for_seconds(120, 91.0),
            [(60, Level::Clear, Level::Warning, Reason::Value)]
        );
        story
    }
}

use Level::{Clear, Critical, Warning};

const MINUTE: i64 = 60;

#[test]
fn case_1_a_short_rise_raises_nothing() {
    let mut story = Story::new(RULE);
    assert_eq!(story.for_seconds(30, 50.0), []);
    assert_eq!(story.for_seconds(MINUTE, 91.0), []);
    assert!(story.alert().is_pending());
    assert_eq!(story.for_seconds(10 * MINUTE, 90.0), []);
    assert!(!story.alert().is_pending());
}

#[test]
fn case_2_and_3_raised_after_a_minute_and_stays_until_the_clear_value() {
    let mut story = Story::raised(RULE);
    assert_eq!(story.for_seconds(60 * MINUTE, 85.0), []);
    assert_eq!(story.level(), Warning);
    assert_eq!(story.for_seconds(60 * MINUTE, 80.1), []);
    assert_eq!(story.level(), Warning);
}

#[test]
fn case_4_and_5_one_alert_that_changes_its_level() {
    let mut story = Story::raised(RULE);
    assert_eq!(
        story.for_seconds(2 * MINUTE, 99.0),
        [(180, Warning, Critical, Reason::Value)]
    );
    assert_eq!(story.for_seconds(MINUTE, 95.0), []);
    assert_eq!(story.level(), Critical);
    assert_eq!(
        story.for_seconds(MINUTE, 85.0),
        [(300, Critical, Warning, Reason::Value)]
    );
}

#[test]
fn a_jump_from_clear_to_critical_is_one_message() {
    let mut story = Story::new(RULE);
    assert_eq!(
        story.for_seconds(2 * MINUTE, 99.0),
        [(60, Clear, Critical, Reason::Value)]
    );
}

#[test]
fn each_level_waits_for_itself() {
    let mut story = Story::new(RULE);
    assert_eq!(story.for_seconds(30, 95.0), []);
    let messages = story.for_seconds(2 * MINUTE, 99.0);
    assert_eq!(
        messages,
        [
            (60, Clear, Warning, Reason::Value),
            (90, Warning, Critical, Reason::Value)
        ]
    );
}

#[test]
fn case_6_clear_after_a_quarter_of_an_hour() {
    let mut story = Story::raised(RULE);
    assert_eq!(
        story.for_seconds(20 * MINUTE, 80.0),
        [(120 + 900, Warning, Clear, Reason::Value)]
    );
}

#[test]
fn case_7_well_for_a_moment_is_the_same_alert() {
    let mut story = Story::raised(RULE);
    assert_eq!(story.for_seconds(5 * MINUTE, 50.0), []);
    assert_eq!(story.for_seconds(30, 91.0), []);
    assert_eq!(story.alert().raised_ms, Some(60_000));
    // The quarter of an hour starts again.
    assert_eq!(story.for_seconds(14 * MINUTE, 50.0), []);
    assert_eq!(story.for_seconds(30 * MINUTE, 50.0).len(), 1);
}

#[test]
fn case_8_and_9_missing_data_keeps_the_level() {
    for missing in [None, Some(f64::NAN)] {
        let mut story = Story::raised(RULE);
        assert_eq!(story.for_seconds(120 * MINUTE, missing), []);
        assert_eq!(story.level(), Warning);
        assert_eq!(story.alert().no_data_since_ms, Some(120_000));
        assert_eq!(story.for_seconds(MINUTE, 85.0), []);
        assert_eq!(
            (story.level(), story.alert().no_data_since_ms),
            (Warning, None)
        );
    }
}

#[test]
fn case_10_the_time_to_clear_counts_only_data() {
    let mut story = Story::raised(RULE);
    assert_eq!(story.for_seconds(10 * MINUTE, 50.0), []);
    assert_eq!(story.for_seconds(60 * MINUTE, None), []);
    let back = story.seconds;
    assert_eq!(
        story.for_seconds(20 * MINUTE, 50.0),
        [(back + 900, Warning, Clear, Reason::Value)]
    );
}

#[test]
fn case_11_missing_data_of_a_clear_alert_is_only_shown() {
    let mut story = Story::new(RULE);
    assert_eq!(story.for_seconds(MINUTE, 50.0), []);
    assert_eq!(story.for_seconds(120 * MINUTE, None), []);
    assert_eq!(
        (story.level(), story.alert().no_data_since_ms),
        (Clear, Some(60_000))
    );
}

#[test]
fn case_12_a_gap_starts_the_minute_again() {
    let mut story = Story::new(RULE);
    assert_eq!(story.for_seconds(MINUTE, 91.0), []);
    assert_eq!(story.for_seconds(30, None), []);
    assert_eq!(
        story.for_seconds(2 * MINUTE, 91.0),
        [(150, Clear, Warning, Reason::Value)]
    );
}

#[test]
fn case_13_what_was_removed_has_no_alert() {
    for (value, told) in [
        (91.0, vec![(120, Warning, Clear, Reason::Removed)]),
        (50.0, vec![]),
    ] {
        let mut story = Story::new(RULE);
        story.for_seconds(2 * MINUTE, value);
        story.world.removed.push("/");
        assert_eq!(story.for_seconds(MINUTE, None), told);
        assert_eq!(
            story
                .engine
                .alerts()
                .map(|(_, alerts, _)| alerts.len())
                .sum::<usize>(),
            0
        );
    }
}

#[test]
fn case_14_a_restart_tells_nothing_again() {
    let mut story = Story::raised(RULE);
    let before = story.alert().clone();
    let saved = serde_json::to_string(&story.engine.save()).expect("a state is JSON");
    story.engine =
        engine(RULE, serde_json::from_str(&saved).expect("a saved state")).expect("correct rules");
    assert_eq!(story.alert(), &before);
    assert_eq!(story.for_seconds(60 * MINUTE, 85.0), []);
    assert_eq!(story.alert().raised_ms, Some(60_000));
}

#[test]
fn case_15_an_error_changes_nothing() {
    let mut story = Story::raised(RULE);
    let before = story.alert().clone();
    story.world.fails = true;
    assert_eq!(story.for_seconds(60 * MINUTE, 50.0), []);
    assert_eq!(story.alert(), &before);
    let (_, _, error) = story.engine.alerts().next().expect("a rule");
    assert_eq!(error, Some("no answer"));
}

#[test]
fn case_16_the_guard_comes_before_the_value() {
    let rule = RULE.to_owned() + "        when: busy > 5\n";
    for value in [99.0, f64::NAN] {
        let mut story = Story::new(&rule);
        story.world.rows.insert("busy > bool 5", vec![("/", 1.0)]);
        assert_eq!(
            story.for_seconds(2 * MINUTE, 91.0),
            [(60, Clear, Warning, Reason::Value)]
        );
        story.world.rows.insert("busy > bool 5", vec![("/", 0.0)]);
        assert_eq!(
            story.for_seconds(20 * MINUTE, value),
            [(1020, Warning, Clear, Reason::Value)]
        );
    }
}

#[test]
fn a_guard_without_data_ends_nothing_and_raises_nothing() {
    let rule = RULE.to_owned() + "        when: busy > 5\n";
    let mut story = Story::new(&rule);
    assert_eq!(story.for_seconds(10 * MINUTE, 99.0), []);
    assert_eq!(story.alert().no_data_since_ms, Some(0));
    story.world.rows.insert("busy > bool 5", vec![("/", 1.0)]);
    let raised = story.seconds + MINUTE;
    assert_eq!(
        story.for_seconds(2 * MINUTE, 91.0),
        [(raised, Clear, Warning, Reason::Value)]
    );
    story.world.rows.clear();
    assert_eq!(story.for_seconds(60 * MINUTE, 91.0), []);
    assert_eq!(story.level(), Warning);
    // But a value that is well is well with any guard.
    let well = story.seconds + 15 * MINUTE;
    assert_eq!(
        story.for_seconds(20 * MINUTE, 50.0),
        [(well, Warning, Clear, Reason::Value)]
    );
}

#[test]
fn the_guard_of_a_level_is_only_for_that_level() {
    let rule = RULE.replace("clear: 90}", "clear: 90, when: free < 5}");
    let mut story = Story::new(&rule);
    assert_eq!(
        story.for_seconds(2 * MINUTE, 99.0),
        [(60, Clear, Warning, Reason::Value)]
    );
    story.world.rows.insert("free < bool 5", vec![("/", 1.0)]);
    assert_eq!(
        story.for_seconds(2 * MINUTE, 99.0),
        [(180, Warning, Critical, Reason::Value)]
    );
    story.world.rows.clear();
    assert_eq!(story.for_seconds(MINUTE, 99.0), []);
    story.world.rows.insert("free < bool 5", vec![("/", 0.0)]);
    assert_eq!(
        story.for_seconds(MINUTE, 99.0),
        [(300, Critical, Warning, Reason::Value)]
    );
}

#[test]
fn a_guard_that_can_be_about_no_alert_is_told_and_stops_only_its_level() {
    struct Nodes;

    impl Data for Nodes {
        fn rows(&self, query: &Query, _: i64) -> Result<Vec<Row>, String> {
            let of = |name: &str| Row {
                labels: vec![(name.into(), "a".into())],
                value: 99.0,
            };
            Ok(vec![of(if query.text == "used" { "disk" } else { "node" })])
        }

        fn removed(&self, _: &Rule, _: &Labels, _: i64) -> bool {
            false
        }
    }

    let rule = RULE.replace("clear: 90}", "clear: 90, when: busy > 5}");
    let mut engine = engine(&rule, Saved::default()).expect("correct rules");
    engine.run(0, &Nodes);
    let messages = engine.run(60_000, &Nodes);
    assert_eq!((messages.len(), messages[0].to), (1, Warning));
    let (_, _, error) = engine.alerts().next().expect("a rule");
    assert!(error.expect("an error").contains("the label node"));
}

#[test]
fn a_value_that_is_well_needs_no_guard() {
    let rule = RULE.to_owned() + "        when: busy > 5\n        no_data: {critical: 10m}\n";
    let mut story = Story::new(&rule);
    assert_eq!(story.for_seconds(20 * MINUTE, 85.0), []);
    assert_eq!(story.alert().no_data_since_ms, None);
    let start = story.seconds;
    assert_eq!(
        story.for_seconds(20 * MINUTE, 95.0),
        [(start + 600, Clear, Critical, Reason::NoData)]
    );
    assert_eq!(story.alert().no_data_since_ms, Some(start * 1000));
}

#[test]
fn missing_data_of_the_guard_of_a_level_is_shown_and_counts() {
    let rule = RULE.replace("clear: 90}", "clear: 90, when: free < 5}")
        + "        no_data: {critical: 10m}\n";
    let mut story = Story::new(&rule);
    assert_eq!(
        story.for_seconds(20 * MINUTE, 99.0),
        [
            (60, Clear, Warning, Reason::Value),
            (600, Warning, Critical, Reason::NoData)
        ]
    );
    assert_eq!(story.alert().no_data_since_ms, Some(0));
    // At 95 the guard cannot change anything.
    story.for_seconds(MINUTE, 95.0);
    assert_eq!(story.alert().no_data_since_ms, None);
    assert_eq!(story.level(), Warning);
}

#[test]
fn a_guard_that_is_not_a_number_is_missing_data() {
    let mut story = Story::new(&(RULE.to_owned() + "        when: busy\n"));
    story.world.rows.insert("busy", vec![("/", f64::NAN)]);
    assert_eq!(story.for_seconds(10 * MINUTE, 99.0), []);
    assert_eq!(story.alert().no_data_since_ms, Some(0));
}

#[test]
fn each_alert_that_was_told_has_its_end() {
    let rule = "
      - alert: disk
        expr: used > 5
";
    let start = |files: &[&str], saved: Saved| {
        let read = |name: &&str| {
            let file = file::parse(&text(rule), Default::default()).expect("correct rules");
            (name.to_string(), file)
        };
        Engine::new(files.iter().map(read).collect(), Vec::new(), 60_000, saved)
    };
    let mut world = World::default();
    world.rows.insert("used > 5", vec![("/", 9.0)]);
    for files in [["a"], ["c"]] {
        let mut engine = start(&["a", "b"], Saved::default());
        let raised = engine.run(0, &world);
        let mut engine = start(&files, engine.save());
        let ended = engine.run(30_000, &world);
        // In "a" it goes on, and "c" takes the first one over. People know of the second one too.
        assert_eq!([raised.len(), ended.len()], [2, 1]);
        assert_eq!((ended[0].alert, ended[0].to), (raised[1].alert, Clear));
        let ids = engine.alerts().flat_map(|(_, alerts, _)| alerts.values());
        assert_eq!(
            ids.map(|alert| alert.id).collect::<Vec<_>>(),
            [raised[0].alert]
        );
    }
}

#[test]
fn a_changed_rule_keeps_a_level_whose_guard_has_no_data() {
    let rule = RULE.replace("clear: 90}", "clear: 90, when: free < 5}");
    let mut story = Story::new(&rule);
    story.world.rows.insert("free < bool 5", vec![("/", 1.0)]);
    story.for_seconds(2 * MINUTE, 99.0);
    story.world.rows.clear();
    story.change(&rule.replace("above: 90", "above: 91"));
    assert_eq!(story.for_seconds(20 * MINUTE, 99.0), []);
    assert_eq!(story.level(), Critical);
    // The value alone says that the new limit is not reached.
    story.change(&rule.replace("above: 98", "above: 99"));
    let now = story.seconds;
    assert_eq!(
        story.for_seconds(MINUTE, 99.0),
        [(now, Critical, Warning, Reason::RuleChanged)]
    );
}

#[test]
fn a_restart_that_misses_no_run_changes_nothing() {
    let mut story = Story::new(&RULE.replace("for: 1m", "for: 5m"));
    assert_eq!(story.for_seconds(5 * MINUTE, 91.0), []);
    story.change(&RULE.replace("for: 1m", "for: 5m"));
    story.engine.after_outage(329_000);
    story.seconds = 329;
    assert_eq!(
        story.for_seconds(30, 91.0),
        [(329, Clear, Warning, Reason::Value)]
    );
}

#[test]
fn the_time_that_the_agent_was_off_is_not_missing_data() {
    let rule = RULE.to_owned() + "        no_data: {warning: 1m, critical: 30m}\n";
    let mut story = Story::new(&rule);
    story.for_seconds(30, 50.0);
    assert_eq!(
        story.for_seconds(2 * MINUTE, None),
        [(90, Clear, Warning, Reason::NoData)]
    );
    // The last run was at 120, after 90 seconds without data; 48 minutes later there are 28.5 minutes left.
    story.change(&rule);
    story.seconds = 120 + 48 * MINUTE;
    story.engine.after_outage(story.seconds * 1000);
    let start = story.seconds;
    assert_eq!(
        story.for_seconds(40 * MINUTE, None),
        [(start + 1710, Warning, Critical, Reason::NoData)]
    );
}

#[test]
fn an_ordinary_alert_in_a_renamed_group_is_not_told_again() {
    let rule = "
      - alert: disk
        expr: used > 5
";
    let run = |group: &str, saved: Saved, time_ms: i64| {
        let text = text(rule).replace("name: g", &format!("name: {group}"));
        let file = file::parse(&text, Default::default()).expect("correct rules");
        let mut engine = Engine::new(vec![("f".into(), file)], Vec::new(), 60_000, saved);
        let mut world = World::default();
        world.rows.insert("used > 5", vec![("/", 9.0)]);
        let messages = engine.run(time_ms, &world);
        (engine.save(), messages.len())
    };
    let (saved, told) = run("g", Saved::default(), 0);
    assert_eq!(told, 1);
    assert_eq!(run("h", saved, 30_000).1, 0);
}

#[test]
fn a_guard_can_name_another_dimension() {
    let label = |disk: &str, dimension: &str| -> Labels {
        let names = ["disk", "netdata_dimension_id", "netdata_dimension_name"];
        let values = [disk, dimension, dimension];
        names
            .into_iter()
            .zip(values)
            .map(|(name, value)| (name.into(), value.into()))
            .collect()
    };
    struct Dimensions(Vec<Row>, Vec<Row>);

    impl Data for Dimensions {
        fn rows(&self, query: &Query, _: i64) -> Result<Vec<Row>, String> {
            Ok(if query.text == "used" {
                self.0.clone()
            } else {
                self.1.clone()
            })
        }

        fn removed(&self, _: &Rule, _: &Labels, _: i64) -> bool {
            false
        }
    }

    let row = |disk, dimension| Row {
        labels: label(disk, dimension),
        value: 99.0,
    };
    let data = Dimensions(
        vec![row("/", "used"), row("/", "reserved"), row("/data", "used")],
        vec![row("/", "total")],
    );
    let raised = |guard: &str| {
        let rule = format!("{RULE}        when: '{guard}'\n").replace("for: 1m", "for: 0s");
        engine(&rule, Saved::default())
            .expect("correct rules")
            .run(0, &data)
            .len()
    };
    // Both dimensions of the disk that the guard is about.
    assert_eq!(raised(r#"used{netdata_dimension_id="total"} > 5"#), 2);
    assert_eq!(raised(r#"used{netdata_dimension_name="total"} > 5"#), 2);
    // These give a row for each dimension, so only the same dimension counts.
    assert_eq!(raised("used > 5"), 0);
    assert_eq!(raised(r#"used{netdata_dimension_id=~"total|x"} > 5"#), 0);
    assert_eq!(raised(r#"used{netdata_dimension_id="total"} > used"#), 0);
}

#[test]
fn case_17_a_changed_limit_judges_again() {
    for (value, limits, told) in [
        // 92 is well now, although it is above the value at which a raised alert ends.
        (
            92.0,
            "above: 95, clear: 90",
            vec![(120, Warning, Clear, Reason::RuleChanged)],
        ),
        (97.0, "above: 95, clear: 90", vec![]),
    ] {
        let mut story = Story::new(RULE);
        assert_eq!(
            story.for_seconds(2 * MINUTE, value),
            [(60, Clear, Warning, Reason::Value)]
        );
        story.change(&RULE.replace("above: 90, clear: 80", limits));
        assert_eq!(story.for_seconds(MINUTE, value), told);
    }
}

#[test]
fn a_change_waits_for_the_data() {
    let mut story = Story::raised(RULE);
    story.change(&RULE.replace("above: 90, clear: 80", "above: 95, clear: 90"));
    assert_eq!(story.for_seconds(10 * MINUTE, None), []);
    assert_eq!(
        story.for_seconds(MINUTE, 92.0),
        [(720, Warning, Clear, Reason::RuleChanged)]
    );
}

#[test]
fn a_change_of_another_rule_does_not_touch_the_alert() {
    let other = "
      - alert: other
        expr: used
        warning: {above: 200}
";
    let mut story = Story::raised(&(RULE.to_owned() + other));
    story.for_seconds(MINUTE, 85.0);
    story.change(&(other.replace("200", "300") + RULE));
    assert_eq!(story.for_seconds(60 * MINUTE, 85.0), []);
    let raised = story
        .engine
        .alerts()
        .flat_map(|(_, alerts, _)| alerts.values())
        .filter(|alert| alert.shown() == Warning);
    assert_eq!(raised.count(), 1);
}

#[test]
fn a_rule_that_is_gone_ends_its_alerts() {
    let mut story = Story::raised(RULE);
    story.change(&RULE.replace("alert: disk", "alert: renamed"));
    assert_eq!(
        story.for_seconds(30, 50.0),
        [(120, Warning, Clear, Reason::RuleChanged)]
    );
}

#[test]
fn no_data_can_raise_and_leaves_the_level_below_it_alone() {
    let rule = RULE.to_owned() + "        no_data: {warning: 5m, critical: 10m}\n";
    let mut story = Story::new(&rule);
    // Between the two limits, where only a raised alert stays raised.
    assert_eq!(story.for_seconds(MINUTE, 85.0), []);
    let messages = story.for_seconds(20 * MINUTE, None);
    assert_eq!(
        messages,
        [
            (360, Clear, Warning, Reason::NoData),
            (660, Warning, Critical, Reason::NoData)
        ]
    );
    assert_eq!(
        story.for_seconds(MINUTE, 85.0),
        [(1260, Critical, Clear, Reason::Value)]
    );
}

#[test]
fn an_alert_can_be_only_about_missing_data() {
    let rule = "
      - alert: silent
        expr: used
        no_data: {warning: 1m, critical: 10m}
";
    let mut story = Story::new(rule);
    assert_eq!(story.for_seconds(MINUTE, 1e9), []);
    let messages = story.for_seconds(20 * MINUTE, None);
    assert_eq!(
        messages,
        [
            (120, Clear, Warning, Reason::NoData),
            (660, Warning, Critical, Reason::NoData)
        ]
    );
    let back = story.seconds;
    assert_eq!(
        story.for_seconds(MINUTE, 0.0),
        [(back, Critical, Clear, Reason::Value)]
    );
}

#[test]
fn the_end_of_an_alert_can_stay_untold() {
    let quiet = RULE.to_owned() + "        notify_clear: false\n";
    let loud = quiet.clone() + "overrides: [{alert: disk, notify_clear: true}]\n";
    for (rule, end_is_sent) in [(&quiet, false), (&loud, true)] {
        let mut story = Story::new(rule);
        story.world.rows.insert("used", vec![("/", 99.0)]);
        let raised = story.go(2 * MINUTE);
        assert!(raised[0].is_sent);
        story.world.rows.insert("used", vec![("/", 50.0)]);
        let end = story.go(20 * MINUTE);
        assert_eq!((end.len(), end[0].is_sent), (1, end_is_sent));
        story.world.rows.insert("used", vec![("/", 99.0)]);
        story.go(2 * MINUTE);
        story.change("");
        assert_eq!(story.go(30)[0].is_sent, end_is_sent);
    }
}

#[test]
fn no_data_can_mean_well() {
    let mut story = Story::raised(&(RULE.to_owned() + "        no_data: clear\n"));
    assert_eq!(
        story.for_seconds(20 * MINUTE, None),
        [(1020, Warning, Clear, Reason::Value)]
    );
}

#[test]
fn an_override_is_for_the_alerts_with_its_labels() {
    let changes = "
overrides:
  - alert: disk
    labels: {disk: /data}
    warning: {above: 95, clear: 92}
    critical: off
    notify: silent
  - alert: disk
    labels: {disk: /tmp}
    enabled: false
  - alert: disk
    notify: everybody
";
    let mut story = Story::new(&(RULE.to_owned() + changes));
    story.world.rows.insert(
        "used",
        ["/", "/data", "/tmp"].map(|disk| (disk, 93.0)).into(),
    );
    let notified = |messages: Vec<Message>| {
        let one = |message: Message| (message.labels[1].1.clone(), message.to, message.notify);
        messages.into_iter().map(one).collect::<Vec<_>>()
    };
    assert_eq!(
        notified(story.go(5 * MINUTE)),
        [("/".into(), Warning, Some("everybody".into()))]
    );
    story.world.rows.insert(
        "used",
        ["/", "/data", "/tmp"].map(|disk| (disk, 99.0)).into(),
    );
    assert_eq!(
        notified(story.go(5 * MINUTE)),
        [
            ("/".into(), Critical, Some("everybody".into())),
            ("/data".into(), Warning, Some("silent".into()))
        ]
    );
}

#[test]
fn an_override_for_labels_comes_on_top_of_the_general_one() {
    let changes = "
overrides:
  - {alert: disk, labels: {disk: /data}, warning: {above: 95, clear: 92}}
  - {alert: disk, for: 5m, notify: me}
";
    let mut story = Story::new(&(RULE.to_owned() + changes));
    story
        .world
        .rows
        .insert("used", vec![("/", 93.0), ("/data", 96.0)]);
    let messages = story.go(10 * MINUTE);
    let told = messages.iter().map(|message| {
        let disk = &*message.labels[1].1;
        (message.time_ms / 1000, disk, message.notify.as_deref())
    });
    let me = Some("me");
    assert_eq!(
        told.collect::<Vec<_>>(),
        [(300, "/", me), (300, "/data", me)]
    );
    // 94 is well for the other limit only.
    story.world.rows.insert("used", vec![("/data", 94.0)]);
    let change = "overrides: [{alert: disk, labels: {disk: /data}, warning: {above: 95, clear: 92}}, {alert: disk, for: 5m}]\n";
    let mut story = Story::new(&(RULE.to_owned() + change));
    story
        .world
        .rows
        .insert("used", vec![("/", 94.0), ("/data", 94.0)]);
    assert_eq!(story.go(10 * MINUTE).len(), 1);
}

/// Which limit counts, as in `warning` of the settings: of the rule, a file and the dashboard, each for all disks and for one.
#[test]
fn the_dashboard_comes_on_top_of_the_files_and_a_label_on_top_of_both() {
    let change = |labels: &str, limit: i32| {
        format!("{{alert: disk, {labels} warning: {{above: {limit}, clear: 1}}}}")
    };
    let one = "labels: {disk: /data},";
    let sources = [
        change("", 10),
        change("", 20),
        change(one, 30),
        change(one, 40),
    ];
    for present in 0..16 {
        let part = |indexes: [usize; 2]| {
            let present = indexes
                .into_iter()
                .filter(|index| present >> index & 1 == 1);
            let texts: Vec<_> = present.map(|index| &*sources[index]).collect();
            let text = text(&format!("{RULE}overrides: [{}]\n", texts.join(", ")));
            file::parse(&text, Default::default()).expect("a correct file")
        };
        let (file, dashboard) = (part([0, 2]), part([1, 3]).overrides);
        let files = vec![("f".into(), file)];
        let mut engine = Engine::new(files, dashboard, 60_000, Saved::default());
        let mut world = World::default();
        world.rows.insert("used", vec![("/", 0.0), ("/data", 0.0)]);
        engine.run(0, &world);
        assert_eq!(engine.override_problems(), [""; 0]);
        let limit = |disk: &str| {
            let (rule, alerts, _) = engine.alerts().next().expect("a rule");
            let alert = alerts
                .values()
                .find(|alert| alert.labels.contains(&("disk".into(), disk.into())));
            let settings = engine.settings(rule, alert.expect("an alert"));
            settings.limits[0].as_ref().map(|limit| limit.limit)
        };
        let last = |indexes: &[usize]| {
            let last = indexes
                .iter()
                .rev()
                .find(|index| present >> *index & 1 == 1);
            Some(last.map_or(90.0, |index| 10.0 * (index + 1) as f64))
        };
        assert_eq!(
            (limit("/"), limit("/data")),
            (last(&[0, 1]), last(&[0, 1, 2, 3]))
        );
    }
}

#[test]
fn a_change_of_the_dashboard_that_does_not_fit_is_reported() {
    let parse = |changes: &str| {
        let text = text(&format!("{RULE}overrides: [{changes}]\n"));
        file::parse(&text, Default::default()).expect("a correct file")
    };
    let problems = |file: &str, dashboard: &str| {
        let (file, dashboard) = (parse(file), parse(dashboard).overrides);
        let files = vec![("f".into(), file)];
        Engine::new(files, dashboard, 60_000, Saved::default()).override_problems()
    };
    let clear = "{alert: disk, warning: {clear: 85}}";
    assert_eq!(problems("", clear), [""; 0]);
    let file = "{alert: disk, warning: {above: 70, clear: 60}}";
    assert_eq!(
        problems(file, clear),
        [
            "the override of disk: warning: clear is 85, which is above the limit of 70: the level would end while it is raised"
        ]
    );
    assert_eq!(
        problems(file, "{alert: disk, warning: {above: 99}}"),
        [""; 0]
    );
}

#[test]
fn an_override_that_makes_no_sense_is_reported() {
    for (change, why) in [
        // The clear value of the rule stays, and 70 is below it.
        (
            "{alert: disk, warning: {above: 70}}",
            "the level would end while it is raised",
        ),
        // The labels are for one rule of the two, or for none; this fits neither.
        (
            "{alert: disk, labels: {disk: /}, critical: {clear: 99}}",
            "the level would end while it is raised",
        ),
    ] {
        let mut story = Story::raised(&format!("{RULE}overrides: [{change}]\n"));
        let problems = story.engine.override_problems();
        assert!(problems[0].contains(why), "{problems:?}");
        assert_eq!(story.for_seconds(MINUTE, 91.0), []);
        let error = story.engine.alerts().next().expect("a rule").2;
        assert!(error.expect("an error").contains(why));
    }
}

#[test]
fn a_level_that_does_not_fit_is_all_that_is_passed_over() {
    let change =
        "{alert: disk, warning: {above: 70}, critical: {above: 97}, enabled: false, for: 1m}";
    let story = Story::new(&format!("{RULE}overrides: [{change}]\n"));
    assert_eq!(story.engine.override_problems().len(), 1);
    let rules = file::parse(&text(RULE), Default::default()).expect("a correct file");
    let rule = &rules.groups[0].rules[0];
    let changes = text(&format!("{RULE}overrides: [{change}]\n"));
    let changes = file::parse(&changes, Default::default()).expect("a correct file");
    let (settings, problem) = changes.overrides[0].apply(rule, &rule.settings);
    assert!(problem.is_some_and(|problem| problem.starts_with("warning: ")));
    let limits = settings.limits.map(|limit| limit.map(|limit| limit.limit));
    assert_eq!(limits, [Some(90.0), Some(97.0)]);
    assert!(!settings.enabled && settings.hold_ms == MINUTE * 1000);
}

#[test]
fn levels_that_are_switched_off_do_not_come_back() {
    // The user switched off the only level that a later version of the rule has.
    let rule = RULE.lines().filter(|line| !line.contains("critical:"));
    let rule = rule.map(|line| format!("{line}\n")).collect::<String>();
    let change = "overrides: [{alert: disk, warning: off}]\n";
    let mut story = Story::new(&format!("{rule}{change}"));
    assert_eq!(story.for_seconds(5 * MINUTE, 99.0), []);
    assert!(story.engine.override_problems()[0].contains("no level is left"));
}

#[test]
fn below_works_like_above() {
    let rule = "
      - alert: free
        expr: used
        warning: {below: 20, clear: 30}
        critical: {at_most: 10}
";
    let mut story = Story::new(rule);
    assert_eq!(story.for_seconds(MINUTE, 20.0), []);
    assert_eq!(
        story.for_seconds(MINUTE, 19.0),
        [(60, Clear, Warning, Reason::Value)]
    );
    assert_eq!(
        story.for_seconds(MINUTE, 10.0),
        [(120, Warning, Critical, Reason::Value)]
    );
    assert_eq!(
        story.for_seconds(MINUTE, 10.1),
        [(180, Critical, Warning, Reason::Value)]
    );
    assert_eq!(story.for_seconds(MINUTE, 29.9), []);
    assert_eq!(
        story.for_seconds(MINUTE, 30.0),
        [(300, Warning, Clear, Reason::Value)]
    );
}

#[test]
fn a_rule_can_have_its_own_interval() {
    let mut story = Story::new(&(RULE.replace("for: 1m", "for: 0s") + "        every: 5m\n"));
    assert_eq!(story.for_seconds(30, 50.0), []);
    assert_eq!(
        story.for_seconds(10 * MINUTE, 99.0),
        [(300, Clear, Critical, Reason::Value)]
    );
}

#[test]
fn problems_of_a_file_have_their_place() {
    let problems = |rule: &str| {
        let problems = file::parse(&text(rule), Default::default()).expect_err("a wrong file");
        problems.iter().map(ToString::to_string).collect::<Vec<_>>()
    };
    let rule = "
      - alert: disk
        expr: used +
        warning: {above: 90, clear: 95}
        critical: {clear: 90}
        unti: '%'
        no_data: maybe
        labels: {level: '{{ $value }}'}
        for: soon
";
    assert_eq!(
        problems(rule),
        [
            "6:15: line 1, column 7 of the expression: 1:7: parse error: unexpected end of input",
            "7:18: clear is 95, which is above the limit of 90: the level would end while it is raised",
            "8:19: the level needs one of above, below, at_least and at_most",
            "9:9: the field \"unti\" is not known here",
            "10:18: expected keep, clear, or a level with a time such as {critical: 10m}",
            "11:25: the label level changes with the value, so each value would be another alert",
            "12:14: \"soon\" is not a duration such as 5m or 1h30m",
        ]
    );
    let ordinary = "
      - alert: disk
        expr: used > 5
        when: busy
        no_data: {}
";
    assert_eq!(
        problems(ordinary),
        [
            "7:9: when is only for a rule with warning or critical",
            "8:18: no_data needs a level with a time such as {critical: 10m}"
        ]
    );
    let overrides = "
overrides:
  - {alert: disk, notify: me}
  - {alert: disk, labels: {disk: /}, enabled: false}
  - {alert: disk, for: 1m}
  - {alert: disk, labels: {disk: /, node: a}, for: 1m}
";
    let never = "this override is never used: one before it is for the same alerts";
    assert_eq!(
        problems(overrides),
        [format!("8:5: {never}"), format!("9:5: {never}")]
    );
}

#[test]
fn a_filter_reads_as_missing_data() {
    let level = "warning: {above: 9}";
    let wrong = [
        ("used > 5", level),
        ("(used > 5)", "no_data: {critical: 10m}"),
        ("used > 5 and busy", level),
        ("count(used == 0)", level),
        ("absent(used)", "warning: {above: 0}"),
        ("topk(3, used)", level),
        ("used", "warning: {above: 9, when: busy > 5 and free < 5}"),
        (
            "used",
            "warning: {above: 9}\n        when: busy > bool 5 and free < bool 5",
        ),
        (
            "used",
            "no_data: clear\n        warning: {above: 9, when: count(busy > 5)}",
        ),
    ];
    let right = [
        ("used > bool 5", level),
        ("sum(used == bool 0)", level),
        (
            "used > 5 and busy",
            "warning: {above: 9}\n        no_data: clear",
        ),
        (
            "used",
            "warning: {above: 9, when: (busy > bool 5) * (free < bool 5)}",
        ),
        ("used", "warning: {above: 9, when: busy > 5}"),
    ];
    let cases = wrong
        .map(|rule| (rule, 1))
        .into_iter()
        .chain(right.map(|rule| (rule, 0)));
    for ((expr, rest), count) in cases {
        let rule = format!("\n      - alert: disk\n        expr: {expr}\n        {rest}\n");
        let result = file::parse(&text(&rule), Default::default());
        let problems = result.err().unwrap_or_default();
        assert_eq!(problems.len(), count, "{rule}");
        assert!(
            problems
                .iter()
                .all(|problem| problem.message.contains("reads as missing data"))
        );
    }
    let rule = "
      - alert: disk
        expr: used > 5
        warning: {above: 9}
        no_data: clear
overrides: [{alert: disk, no_data: keep}]
";
    let problems = Story::new(rule).engine.override_problems();
    assert!(problems[0].contains("reads as missing data"));
}

#[test]
fn an_override_of_nothing_stops_nothing() {
    let story = Story::raised(&(RULE.to_owned() + "overrides: [{alert: disc, notify: me}]\n"));
    assert_eq!(
        story.engine.override_problems(),
        ["the override of disc: there is no such alert"]
    );
}

#[test]
fn an_override_in_the_other_direction_has_its_own_clear_value() {
    let mut story = Story::new(
        &(RULE.to_owned() + "overrides: [{alert: disk, warning: {below: 10}, critical: off}]\n"),
    );
    assert_eq!(
        story.for_seconds(2 * MINUTE, 5.0),
        [(60, Clear, Warning, Reason::Value)]
    );
    assert_eq!(
        story.for_seconds(20 * MINUTE, 50.0),
        [(1020, Warning, Clear, Reason::Value)]
    );
}

#[test]
fn an_override_can_be_for_one_of_two_rules_with_a_name() {
    let other = "
      - alert: disk
        expr: other > 5
";
    let change = |labels: &str| {
        let change =
            format!("overrides: [{{alert: disk, {labels} warning: {{above: 95, clear: 92}}}}]\n");
        let story = Story::new(&(RULE.to_owned() + other + &change));
        story.engine.override_problems()
    };
    assert_eq!(change("labels: {disk: /},"), [""; 0]);
    assert!(change("")[0].contains("its condition is in"));
    // The rule that it does not fit goes on without it, and says so.
    let change = "overrides: [{alert: disk, labels: {disk: /}, warning: {above: 95, clear: 92}}]\n";
    let mut story = Story::new(&(RULE.to_owned() + other + change));
    story.world.rows.insert("other > 5", vec![("/", 9.0)]);
    assert_eq!(
        story.for_seconds(2 * MINUTE, 91.0),
        [(0, Clear, Warning, Reason::Value)]
    );
    // It goes on to the next override too.
    let off = change.replace("}]\n", "}, {alert: disk, enabled: false}]\n");
    let mut switched_off = Story::new(&(RULE.to_owned() + other + &off));
    switched_off
        .world
        .rows
        .insert("other > 5", vec![("/", 9.0)]);
    let messages = switched_off.for_seconds(2 * MINUTE, 91.0);
    assert_eq!(messages, []);
    let errors = story.engine.alerts().map(|(_, _, error)| error.is_some());
    assert_eq!(errors.collect::<Vec<_>>(), [false, true]);
}

#[test]
fn an_empty_label_of_an_override_is_one_that_is_not_there() {
    let change = "overrides: [{alert: disk, labels: {node: ''}, notify: me}]\n";
    let mut story = Story::new(&(RULE.to_owned() + change));
    story.world.rows.insert("used", vec![("/", 91.0)]);
    let messages = story.go(2 * MINUTE);
    assert_eq!(messages[0].notify.as_deref(), Some("me"));
}

#[test]
fn a_clock_that_was_set_back_stops_nothing() {
    let mut story = Story::new(RULE);
    story.seconds = 86_400;
    story.for_seconds(30, 91.0);
    story.seconds = 0;
    assert_eq!(
        story.for_seconds(2 * MINUTE, 91.0),
        [(60, Clear, Warning, Reason::Value)]
    );
}

/// As `RestoreForState` of Prometheus does it.
#[test]
fn the_time_that_the_agent_was_off_does_not_count() {
    for (hold, waited, off_minutes, left) in [
        ("30m", 90, 0, 1710), // the last run was half a minute ago, and nothing was missed
        ("30m", 90, 50, 1740), // what was left at the last run
        ("30m", 1500, 50, 600), // at least ten minutes
        ("30m", 90, 70, 1800), // too long ago
        ("5m", 90, 50, 300),  // a short one starts again
    ] {
        let rule = RULE.replace("for: 1m", &format!("for: {hold}"));
        let mut story = Story::new(&rule);
        assert_eq!(story.for_seconds(waited, 91.0), []);
        story.engine = engine(&rule, story.engine.save()).expect("correct rules");
        story.seconds += off_minutes * MINUTE;
        story.engine.after_outage(story.seconds * 1000);
        let start = story.seconds;
        assert_eq!(
            story.for_seconds(60 * MINUTE, 91.0),
            [(start + left, Clear, Warning, Reason::Value)],
            "{hold}, off for {off_minutes}"
        );
    }
}

#[test]
fn an_outage_keeps_a_raised_alert() {
    let rule = RULE.to_owned() + "        no_data: {critical: 10m}\n";
    let mut story = Story::raised(&rule);
    story.for_seconds(5 * MINUTE, None);
    story.seconds += 50 * MINUTE;
    story.engine.after_outage(story.seconds * 1000);
    // The collectors start later than the alerts.
    assert_eq!(story.for_seconds(2 * MINUTE, None), []);
    assert_eq!(story.for_seconds(MINUTE, 85.0), []);
    assert_eq!(story.level(), Warning);
}

#[test]
fn the_end_of_a_deleted_rule_is_told_even_after_a_restart() {
    let rule = RULE.to_owned() + "        notify: dba\n";
    let other = RULE.replace("alert: disk", "alert: other");
    let mut story = Story::raised(&rule);
    story.change(&other);
    story.change(&other);
    let messages = story.go(MINUTE);
    assert_eq!(messages.len(), 1);
    assert_eq!(
        (messages[0].to, messages[0].notify.as_deref()),
        (Clear, Some("dba"))
    );
    // Back before anybody was told.
    let mut story = Story::raised(&rule);
    story.change(&other);
    story.change(&rule);
    assert_eq!(story.for_seconds(MINUTE, 85.0), []);
    assert_eq!(story.level(), Warning);
}

#[test]
fn a_rule_is_found_again_by_its_query() {
    let same_name = RULE.replace("expr: used", "expr: other");
    let mut story = Story::raised(&(same_name.clone() + RULE));
    story.change(RULE);
    assert_eq!(story.for_seconds(MINUTE, 85.0), []);
    story.change(&(RULE.to_owned() + &same_name));
    assert_eq!(story.for_seconds(MINUTE, 85.0), []);
    let file = file::parse(
        &text(RULE).replace("name: g", "name: renamed"),
        Default::default(),
    );
    story.engine = Engine::new(
        vec![("f2".into(), file.expect("a correct file"))],
        Vec::new(),
        60_000,
        story.engine.save(),
    );
    assert_eq!(story.for_seconds(MINUTE, 85.0), []);
    assert_eq!(story.level(), Warning);
}

#[test]
fn a_changed_rule_waits_from_the_start() {
    let rule = RULE.replace("for: 1m", "for: 30m");
    let mut story = Story::new(&rule);
    assert_eq!(story.for_seconds(29 * MINUTE, 91.0), []);
    story.change(&rule.replace("above: 90", "above: 85"));
    let start = story.seconds;
    assert_eq!(
        story.for_seconds(40 * MINUTE, 91.0),
        [(start + 30 * MINUTE, Clear, Warning, Reason::Value)]
    );
}

#[test]
fn a_limit_counts_what_is_raised() {
    let text = text(RULE).replace("interval: 30s", "interval: 30s\n    limit: 1");
    let file = file::parse(&text, Default::default()).expect("a correct file");
    let mut story = Story::new(RULE);
    story.engine = Engine::new(
        vec![("f".into(), file)],
        Vec::new(),
        60_000,
        Saved::default(),
    );
    let mut go = |disks: &[(&'static str, f64)]| {
        story.world.rows.insert("used", disks.to_vec());
        let told = story.go(2 * MINUTE);
        let (_, alerts, error) = story.engine.alerts().next().expect("a rule");
        let raised = alerts.values().filter(|alert| alert.shown() > Clear);
        (told.len(), raised.count(), error.is_some())
    };
    assert_eq!(
        go(&[("/", 91.0), ("/a", 50.0), ("/b", 50.0)]),
        (1, 1, false)
    );
    // Too many: nothing changes, and the rule says why.
    assert_eq!(go(&[("/", 91.0), ("/a", 91.0), ("/b", 50.0)]), (0, 1, true));
    assert_eq!(
        go(&[("/", 91.0), ("/a", 50.0), ("/b", 50.0)]),
        (0, 1, false)
    );
}

#[test]
fn too_many_alerts_of_an_ordinary_rule_end() {
    let rule = "
      - alert: many
        expr: used > 90
        notify: dba
";
    let text = text(rule).replace("interval: 30s", "interval: 30s\n    limit: 1");
    let file = file::parse(&text, Default::default()).expect("a correct file");
    let mut story = Story::new(rule);
    story.engine = Engine::new(
        vec![("f".into(), file)],
        Vec::new(),
        60_000,
        Saved::default(),
    );
    story.world.rows.insert("used > 90", vec![("/", 91.0)]);
    assert_eq!(story.go(30).len(), 1);
    let both = vec![("/", 91.0), ("/a", 91.0)];
    story.world.rows.insert("used > 90", both);
    let messages = story.go(MINUTE);
    assert_eq!(messages.len(), 1);
    assert_eq!((messages[0].to, messages[0].reason), (Clear, Reason::Limit));
}

#[test]
fn the_label_severity_says_how_bad_an_ordinary_alert_is() {
    let rule = "
      - alert: down
        expr: used
        for: 1m
        labels: {severity: critical}
";
    let mut story = Story::new(rule);
    assert_eq!(
        story.for_seconds(3 * MINUTE, 1.0),
        [(60, Clear, Critical, Reason::Value)]
    );
    assert_eq!(
        story.for_seconds(MINUTE, None),
        [(180, Critical, Clear, Reason::Value)]
    );
}

#[test]
fn each_alert_has_a_number_of_its_own() {
    let mut story = Story::raised(RULE);
    let first = story.alert().id;
    story.change(&RULE.replace("for: 1m", "for: 2m"));
    assert_eq!(story.alert().id, first);
    story
        .world
        .rows
        .insert("used", vec![("/", 91.0), ("/a", 91.0)]);
    let messages = story.go(5 * MINUTE);
    assert_eq!(messages.len(), 1);
    assert_eq!(messages[0].alert, first + 1);
    // What ended does not give its number to the next one.
    story.change("\n      - alert: other\n        expr: used\n");
    story.go(MINUTE);
    let numbers = story
        .engine
        .alerts()
        .flat_map(|(_, alerts, _)| alerts.values().map(|alert| alert.id));
    assert_eq!(numbers.collect::<Vec<_>>(), [first + 2, first + 3]);
}

#[test]
fn the_engine_knows_when_it_has_something_to_do() {
    let mut story = Story::new(&(RULE.to_owned() + "        every: 20s\n"));
    assert_eq!(story.engine.next_run_ms(1_000), Some(1_000));
    story.engine.run(1_000, &story.world);
    assert_eq!(story.engine.next_run_ms(1_000), Some(20_000));
    story.engine.run(20_000, &story.world);
    assert_eq!(story.engine.next_run_ms(20_000), Some(30_000));
    assert_eq!(story.engine.next_run_ms(35_000), Some(35_000));
    // The clock was set back.
    assert_eq!(story.engine.next_run_ms(5_000), Some(5_000));
    let nothing = Engine::new(Vec::new(), Vec::new(), 60_000, story.engine.save());
    assert_eq!(nothing.next_run_ms(35_000), None);
}
