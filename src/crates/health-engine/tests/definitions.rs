// SPDX-License-Identifier: GPL-3.0-or-later
//! Alerts in files and from the configuration page: what is read, what is refused, and that a rule stays the same on its way
//! from one to the other. The cases are those of the unit tests in C.

use netdata_health_engine::definition::Comparison::{self, *};
use netdata_health_engine::definition::{
    Definition, Item, Need, Program, read_file, read_payload, write_file,
};
use netdata_health_engine::rule::{Delay, Repeat, Rule};

const NAN: f64 = f64::NAN;

const PROGRAM: Program<'_> = Program {
    own: b"/usr/libexec/netdata/plugins.d/alarm-notify.sh",
    is_saved: false,
};

fn rules(text: &str) -> Vec<Definition> {
    let items = read_file(text.as_bytes(), b"unittest", Repeat::default());
    let rules = items.into_iter().filter_map(|item| match item {
        Item::Rule(rule) => Some(*rule),
        Item::Problem(_) => None,
    });
    rules.collect()
}

/// The only rule of a file.
fn rule(lines: &str) -> Definition {
    let mut rules = rules(&format!("alarm: unittest\non: chart\n{lines}\n"));
    assert_eq!(rules.len(), 1, "{lines}");
    rules.remove(0)
}

/// `None` if the line is refused: the alert is then disabled.
fn lookup(line: &str) -> Option<Definition> {
    let definition = rule(&format!("lookup: {line}"));
    definition.rule.enabled.then_some(definition)
}

fn is_same(number: f64, expected: f64) -> bool {
    number == expected || number.is_nan() && expected.is_nan()
}

/// The rules of a payload, each with the members of its `config`.
fn payload(rules: &[&str]) -> String {
    let rules = rules
        .iter()
        .map(|config| format!(r#"{{"enabled":true,"type":"instance","config":{{{config}}}}}"#));
    let rules = rules.collect::<Vec<_>>().join(",");
    format!(r#"{{"format_version":1,"rules":[{rules}]}}"#)
}

fn read(payload: &str, need: Need, program: Program<'_>) -> Result<Vec<Definition>, String> {
    let read = read_payload(payload.as_bytes(), b"unittest", need, program);
    read.definitions
        .map_err(|error| String::from_utf8(error).expect("a text"))
}

/// The rules of a payload as the text of a file, as the configuration page asks for it.
fn convert(rules: &[&str]) -> Result<String, String> {
    let definitions = read(&payload(rules), Need::Optional, PROGRAM)?;
    Ok(String::from_utf8(write_file(&definitions)).expect("a text"))
}

/// The `config` of a rule with a query.
fn with_lookup(members: &str) -> String {
    format!(
        r#""value":{{"update_every":1,"database_lookup":{{{members}}}}},"match":{{"on":"chart"}}"#
    )
}

fn lookup_line(file: &str) -> &str {
    let line = file
        .lines()
        .find_map(|line| line.trim().strip_prefix("lookup: "));
    line.expect("a lookup")
}

#[test]
fn groups_and_times_of_lookups() {
    for (line, group, after, before) in [
        ("average -10m", "average", -600, 0),
        ("sum -1m", "sum", -60, 0),
        ("max -10m", "max", -600, 0),
        ("min -5m", "min", -300, 0),
        ("avg -1m", "average", -60, 0),
        ("average -5s", "average", -5, 0),
        ("average -1h", "average", -3600, 0),
        ("average -30s", "average", -30, 0),
        ("average -2h", "average", -7200, 0),
        ("average -20m", "average", -1200, 0),
        ("max -2h at -15m", "max", -7200, -900),
        ("min -10m at -50m", "min", -600, -3000),
        ("average -1m at -10s", "average", -60, -10),
        ("max -2m at -1m", "max", -120, -60),
        ("average -5m at -5m", "average", -300, -300),
        ("average -5s unaligned", "average", -5, 0),
        ("sum -1m unaligned", "sum", -60, 0),
        ("max -10s unaligned", "max", -10, 0),
        ("average -1m unaligned absolute", "average", -60, 0),
        ("sum -10m unaligned absolute", "sum", -600, 0),
        ("average -1m unaligned percentage", "average", -60, 0),
        ("max -10m every 1m of read_errs", "max", -600, 0),
        ("average -10m unaligned of yellow", "average", -600, 0),
        ("average -1m unaligned of anomaly_rate", "average", -60, 0),
        (
            "average -10m unaligned of user,system,softirq,irq,guest",
            "average",
            -600,
            0,
        ),
        (
            "average -1m unaligned absolute of !success,*",
            "average",
            -60,
            0,
        ),
        ("sum -1m unaligned of success", "sum", -60, 0),
        ("max -1s unaligned match-names of BT,NG", "max", -1, 0),
        (
            "average -10m unaligned match-names of used",
            "average",
            -600,
            0,
        ),
        (
            "average -60s unaligned absolute match-names of overwritten",
            "average",
            -60,
            0,
        ),
        ("average -10m unaligned of iowait", "average", -600, 0),
        ("sum -30m unaligned", "sum", -1800, 0),
        ("sum -30m unaligned absolute of out", "sum", -1800, 0),
        ("sum -10m unaligned absolute of received", "sum", -600, 0),
        (
            "average -60s unaligned absolute of ListenOverflows",
            "average",
            -60,
            0,
        ),
        ("sum -1m unaligned absolute", "sum", -60, 0),
        ("countif(>0) -5m", "percentage-of-samples", -300, 0),
        ("countif(>1) -5m", "percentage-of-samples", -300, 0),
        ("countif(>100) -5m", "percentage-of-samples", -300, 0),
        (
            "countif(>2.00) -10m unaligned of *",
            "percentage-of-samples",
            -600,
            0,
        ),
        (
            "countif(>0) -1m unaligned absolute",
            "percentage-of-samples",
            -60,
            0,
        ),
        ("percentile(99) -5m", "percentile95", -300, 0),
        ("percentile(75) -1h", "percentile95", -3600, 0),
        ("percentile(90) -10m unaligned", "percentile95", -600, 0),
        ("percentile25 -10m", "percentile25", -600, 0),
        ("percentile50 -10m", "percentile50", -600, 0),
        ("percentile75 -10m", "percentile75", -600, 0),
        ("percentile90 -10m", "percentile90", -600, 0),
        ("percentile95 -10m", "percentile95", -600, 0),
        ("percentile97 -10m", "percentile97", -600, 0),
        ("percentile98 -10m", "percentile98", -600, 0),
        ("percentile99 -10m", "percentile99", -600, 0),
        ("trimmed-mean1 -10m", "trimmed-mean1", -600, 0),
        ("trimmed-mean2 -10m", "trimmed-mean2", -600, 0),
        ("trimmed-mean3 -10m", "trimmed-mean3", -600, 0),
        ("trimmed-mean5 -10m", "trimmed-mean5", -600, 0),
        ("trimmed-mean10 -10m", "trimmed-mean10", -600, 0),
        ("trimmed-mean15 -10m", "trimmed-mean15", -600, 0),
        ("trimmed-mean20 -10m", "trimmed-mean20", -600, 0),
        ("trimmed-mean25 -10m", "trimmed-mean25", -600, 0),
        ("trimmed-median1 -10m", "trimmed-median1", -600, 0),
        ("trimmed-median5 -10m", "trimmed-median5", -600, 0),
        ("median -10m", "median", -600, 0),
        ("median -5m unaligned", "median", -300, 0),
        ("stddev -10m", "stddev", -600, 0),
        ("stddev -5m unaligned", "stddev", -300, 0),
        ("cv -10m", "cv", -600, 0),
        ("ses -10m", "ses", -600, 0),
        ("ema -10m", "ses", -600, 0),
        ("des -10m", "des", -600, 0),
        ("incremental-sum -10m", "incremental_sum", -600, 0),
        ("extremes -10m", "extremes", -600, 0),
    ] {
        let definition = lookup(line).expect(line);
        assert_eq!(definition.lookup.group.name(), group, "{line}");
        let rule = definition.rule;
        assert_eq!((rule.after, rule.before), (after, before), "{line}");
    }
}

/// Without an operator it is `=`, without a number 0 or the default of the group. A number that is none stands for a gap or
/// the sample before.
#[test]
fn conditions_and_numbers_of_lookups() {
    let groups: [(_, _, &[_]); _] = [
        (
            "countif",
            "percentage-of-samples",
            &[
                (">0.5", Greater, 0.5),
                (">=0.5", GreaterOrEqual, 0.5),
                ("<0.5", Less, 0.5),
                ("<=0.5", LessOrEqual, 0.5),
                ("!=0.5", NotEqual, 0.5),
                ("<>0.5", NotEqual, 0.5),
                ("0.5", Equal, 0.5),
                ("=0.5", Equal, 0.5),
                (":0.5", Equal, 0.5),
                ("==0.5", Equal, 0.5),
                ("!5", NotEqual, 5.0),
                (">0", Greater, 0.0),
                (">1", Greater, 1.0),
                (">100", Greater, 100.0),
                (">.5", Greater, 0.5),
                ("<.25", Less, 0.25),
                ("=.5", Equal, 0.5),
                (">=.1", GreaterOrEqual, 0.1),
                (">-.5", Greater, -0.5),
                ("<-.25", Less, -0.25),
                (">-3", Greater, -3.0),
                (">=-3", GreaterOrEqual, -3.0),
                ("<-1.5", Less, -1.5),
                ("=-10", Equal, -10.0),
                (">+5", Greater, 5.0),
                ("=+0", Equal, 0.0),
                (">1e-5", Greater, 1e-5),
                ("<1.5e3", Less, 1500.0),
                (">=1E-10", GreaterOrEqual, 1e-10),
                ("", Equal, 0.0),
                (" >5", Greater, 5.0),
                ("> 5", Greater, 5.0),
                (" > 5 ", Greater, 5.0),
                ("  >=  0.5  ", GreaterOrEqual, 0.5),
                (">2.00", Greater, 2.0),
                ("<:5", LessOrEqual, 5.0),
                (">:5", GreaterOrEqual, 5.0),
                (" >5 ", Greater, 5.0),
                ("=", Equal, 0.0),
                ("==", Equal, 0.0),
                (":", Equal, 0.0),
                (">", Greater, 0.0),
                ("<", Less, 0.0),
                ("!", NotEqual, 0.0),
                ("!=", NotEqual, 0.0),
                ("<>", NotEqual, 0.0),
            ],
        ),
        (
            "percentile",
            "percentile95",
            &[
                (" 95 ", Equal, 95.0),
                ("95", Equal, 95.0),
                ("", Equal, 95.0),
                (">", Greater, 95.0),
                ("0", Equal, 0.0),
                ("99", Equal, 99.0),
                ("50", Equal, 50.0),
                ("75", Equal, 75.0),
                ("90", Equal, 90.0),
                (">95", Greater, 95.0),
            ],
        ),
        (
            "trimmed-mean",
            "trimmed-mean5",
            &[
                ("5", Equal, 5.0),
                ("", Equal, 5.0),
                (">", Greater, 5.0),
                ("0", Equal, 0.0),
                ("10", Equal, 10.0),
                ("1.00", Equal, 1.0),
                (">=10", GreaterOrEqual, 10.0),
            ],
        ),
        ("trimmed-mean5", "trimmed-mean5", &[("1.00", Equal, 1.0)]),
        (
            "trimmed-median",
            "trimmed-median5",
            &[
                ("5", Equal, 5.0),
                ("", Equal, 5.0),
                (">", Greater, 5.0),
                ("0", Equal, 0.0),
            ],
        ),
        (
            "percentage-of-time",
            "percentage-of-time",
            &[
                ("==gap", Equal, NAN),
                ("!=nan", NotEqual, NAN),
                (" ==gap ", Equal, NAN),
                ("", Equal, 0.0),
            ],
        ),
        (
            "number-of-times",
            "number-of-times",
            &[
                ("<previous", Less, NAN),
                ("<last", Less, NAN),
                ("", Equal, 0.0),
            ],
        ),
        (
            "number-of-flaps",
            "number-of-flaps",
            &[(">=10", GreaterOrEqual, 10.0), ("", Equal, 0.0)],
        ),
        (
            "percentage-of-samples",
            "percentage-of-samples",
            &[(">0", Greater, 0.0)],
        ),
    ];
    for (group, name, cases) in groups {
        for (condition, comparison, operand) in cases {
            let line = format!("{group}({condition}) -10m");
            let Definition { rule, lookup, .. } = lookup(&line).expect(&line);
            assert_eq!(lookup.group.name(), name, "{line}");
            assert_eq!(lookup.comparison, *comparison, "{line}");
            assert!(
                is_same(lookup.operand, *operand),
                "{line}: {}",
                lookup.operand
            );
            assert_eq!((rule.after, rule.before), (-600, 0), "{line}");
        }
    }
}

#[test]
fn lookups_that_are_refused() {
    for line in [
        "average",
        "sum",
        "percentile(95)",
        "countif(>0.5)",
        "invalid -10m",
        "foo -10m",
        "countif(>abc) -10m",
        "percentile(abc) -10m",
        "countif(.) -10m",
        "countif(+.) -10m",
        "countif(-.) -10m",
        "countif(>.) -10m",
        "countif(<.) -10m",
        "countif(>=.) -10m",
        "countif(<=.) -10m",
        "countif(>+.) -10m",
        "countif(<-.) -10m",
        "percentile(.) -10m",
        "countif(===5) -10m",
        "countif(>==5) -10m",
        "countif(<==5) -10m",
        "countif(>::5) -10m",
        "countif(>=:5) -10m",
        "percentage-of-time(==bogus) -10m",
        "percentile(gap) -10m",
        "percentile(previous) -10m",
        "trimmed-mean(gap) -10m",
        "average(previous) -10m",
        "countif(>0.5 -10m",
        "percentile(95 -10m",
        "average -xyz",
        "average abc",
    ] {
        assert!(lookup(line).is_none(), "{line}");
    }
    // An empty line is as if it was not there, which leaves nothing to evaluate.
    let definition = rule("lookup:\nevery: 1s");
    assert_eq!(definition.rule.after, 0);
    assert!(definition.validate().is_err());
}

#[test]
fn a_lookup_says_how_often_to_evaluate() {
    for (after, every, accepted, expected) in [
        // its magnitude is no i32
        (i32::MIN, "", true, 0),
        (i32::MIN, " every 1s", true, 1),
        (i32::MIN + 1, "", true, i32::MAX),
        (-600, " every -1s", false, 600),
        (-600, " every 0s", true, 0),
        (-600, " every 1s", true, 1),
        (-600, " every 10s", true, 10),
        (-1, "", true, 1),
        (i32::MAX, "", true, i32::MAX),
    ] {
        let line = format!("average {after}s{every}");
        let Rule {
            enabled,
            after: read,
            every,
            ..
        } = rule(&format!("lookup: {line}")).rule;
        assert_eq!(
            (enabled, read, every),
            (accepted, after, expected),
            "{line}"
        );
    }
}

/// The identity of the alert depends on the text of the condition.
#[test]
fn spaces_around_a_condition_are_lost() {
    for (line, condition) in [
        ("countif( >5 ) -10m", ">5"),
        ("countif(>5) -10m", ">5"),
        ("countif(\t>5\t) -10m", ">5"),
        ("percentage-of-time( ==gap ) -10m", "==gap"),
        ("number-of-times( <previous ) -10m", "<previous"),
        ("countif(> 5) -10m", "> 5"),
    ] {
        let definition = lookup(line).expect(line);
        let read = String::from_utf8_lossy(&definition.lookup.condition);
        assert_eq!(read, condition, "{line}");
    }
}

#[test]
fn nothing_stays_of_a_condition_that_is_refused() {
    for condition in [">=gap junk", "<previous and >5", ">5 5", ">nonsense", "."] {
        let definition = rule(&format!("lookup: countif({condition}) -10m"));
        assert!(!definition.rule.enabled, "{condition}");
        assert_eq!(definition.lookup.comparison, Equal, "{condition}");
        assert_eq!(definition.lookup.condition, b"", "{condition}");
    }
    for (condition, comparison, operand) in [(">=gap", GreaterOrEqual, NAN), ("!:5", NotEqual, 5.0)]
    {
        let lookup = lookup(&format!("countif({condition}) -10m"))
            .expect(condition)
            .lookup;
        assert_eq!(lookup.comparison, comparison, "{condition}");
        assert!(is_same(lookup.operand, operand), "{condition}");
    }
}

#[test]
fn a_condition_without_a_number_is_about_0() {
    for (condition, comparison) in [
        ("", Equal),
        ("()", Equal),
        ("(   )", Equal),
        ("(>)", Greater),
        ("(<=   )", LessOrEqual),
        ("(!)", NotEqual),
    ] {
        let lookup = lookup(&format!("countif{condition} -10m"))
            .expect(condition)
            .lookup;
        assert_eq!(
            (lookup.comparison, lookup.operand),
            (comparison, 0.0),
            "{condition}"
        );
    }
}

/// Without a `max`, the longest delay is the largest of what the line gives and of what was there.
#[test]
fn delays() {
    let i32_max = format!("up {}s", i32::MAX);
    let i32_min = format!("down {}s multiplier 2", i32::MIN);
    for (line, max_before, up, down, max, multiplier) in [
        ("up 10s", 0, 10, 0, 10, 1.0),
        ("down 15m multiplier 1.5", 0, 0, 900, 1350, 1.5),
        ("up 3s multiplier 0.5", 0, 3, 0, 1, 0.5),
        ("up -3s multiplier 1.5", 0, -3, 0, 0, 1.5),
        ("up 10s multiplier 2 max 7s", 0, 10, 0, 7, 2.0),
        ("up 10s multiplier 0", 0, 10, 0, 10, 1.0),
        ("up 10s multiplier -2", 0, 10, 0, 10, 1.0),
        ("up 10s multiplier nan", 0, 10, 0, 10, 1.0),
        ("up 10s multiplier inf", 0, 10, 0, 10, 1.0),
        ("up 10s multiplier 2 multiplier nan", 0, 10, 0, 10, 1.0),
        ("up 10s multiplier 2 multiplier inf", 0, 10, 0, 10, 1.0),
        ("up 10s multiplier 2 multiplier -5", 0, 10, 0, 10, 1.0),
        ("up 10s multiplier 2 multiplier 0", 0, 10, 0, 10, 1.0),
        ("up 10s multiplier nan multiplier 2", 0, 10, 0, 20, 2.0),
        ("max 7s", 0, 0, 0, 7, 1.0),
        ("up 2s", 5, 2, 0, 5, 1.0),
        // the same number as a float
        ("up 16777220s", 16777219, 16777220, 0, 16777219, 1.0),
        (&i32_max, 0, i32::MAX, 0, i32::MAX, 1.0),
        (&i32_max, i32::MAX - 1, i32::MAX, 0, i32::MAX - 1, 1.0),
        (&i32_min, 0, 0, i32::MIN, 0, 2.0),
        (
            "up 1s multiplier 0x1.fffffep+127",
            0,
            1,
            0,
            i32::MAX,
            f32::MAX,
        ),
    ] {
        let before = format!("delay: up 123s down 456s multiplier 7 max {max_before}s");
        let expected = Delay {
            up,
            down,
            max,
            multiplier,
        };
        assert_eq!(
            rule(&format!("{before}\ndelay: {line}")).rule.delay,
            expected,
            "{line}"
        );
    }
}

fn valid(template: bool) -> Definition {
    let mut definition = rule("every: 1s\ncalc: 1");
    definition.rule.template = template;
    assert_eq!(definition.validate(), Ok(()));
    definition
}

#[test]
fn rules_that_cannot_be_used() {
    for multiplier in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        let mut definition = valid(false);
        definition.rule.delay.multiplier = multiplier;
        assert_eq!(definition.validate(), Err("non-finite delay multiplier"));
    }
    for every in [-1, 0] {
        let mut definition = valid(false);
        definition.rule.every = every;
        definition.rule.calculation = None;
        assert_eq!(definition.validate(), Err("missing update frequency"));
    }
    for (template, why) in [
        (true, "missing match 'on' parameter for context"),
        (false, "missing match 'on' parameter for instance"),
    ] {
        let mut definition = valid(template);
        definition.rule.on.clear();
        assert_eq!(definition.validate(), Err(why));
    }
}

/// The third rule has no `on`. The others of its name stay.
#[test]
fn a_rule_that_cannot_be_used_does_not_affect_the_others_of_its_name() {
    let rules = rules(
        "template: 10min_cpu_usage\non: system.cpu\nhost labels: _os=linux\nevery: 1s\ncalc: 1\n\n\
         template: 10min_cpu_usage\non: system.cpu\nhost labels: _os=windows\nevery: 1s\ncalc: 1\n\n\
         template: 10min_cpu_usage\nhost labels: _os=freebsd\nevery: 1s\ncalc: 1\n\n\
         template: unittest_unrelated\non: system.cpu\nevery: 1s\ncalc: 1\n",
    );
    let used = rules
        .iter()
        .filter(|rule| rule.validate().is_ok())
        .map(|definition| {
            let Rule {
                name,
                template,
                on,
                host_labels,
                ..
            } = &definition.rule;
            assert!(*template);
            [name, on, host_labels].map(|text| std::str::from_utf8(text).expect("a text"))
        });
    let expected = [
        ["10min_cpu_usage", "system.cpu", "_os=linux"],
        ["10min_cpu_usage", "system.cpu", "_os=windows"],
        ["unittest_unrelated", "system.cpu", ""],
    ];
    assert_eq!(used.collect::<Vec<_>>(), expected);
}

#[test]
fn how_often_to_evaluate_in_a_payload() {
    let config = |every: &str| format!(r#""value":{{{every}}},"match":{{"on":"chart"}}"#);
    for (every, has_every) in [
        ("", false),
        (r#""update_every":0"#, false),
        (r#""update_every":1"#, true),
        (r#""update_every":10"#, true),
    ] {
        let file = convert(&[&config(every)]).expect(every);
        assert_eq!(file.contains("every: "), has_every, "{every}: {file}");
    }
    for (every, why) in [
        (r#""update_every":-1"#, "negative"),
        (r#""update_every":"-1""#, "negative"),
        (r#""update_every":-4294967295"#, "negative"),
        (r#""update_every":"-4294967295""#, "negative"),
        (r#""update_every":9223372036854775807"#, "maximum"),
    ] {
        let first = config(r#""update_every":1"#);
        for rules in [&[&*config(every)][..], &[&first, &config(every)]] {
            let error = convert(rules).expect_err(every);
            assert!(error.contains(why), "{every}: {error}");
        }
    }
}

/// A `config` with one of the numbers of a rule.
fn config_with(member: &str, value: &str) -> String {
    let member = match member {
        "after" => format!(r#""value":{{"database_lookup":{{"after":{value}}}}}"#),
        "before" => format!(r#""value":{{"database_lookup":{{"after":1,"before":{value}}}}}"#),
        "max" => format!(r#""value":{{}},"action":{{"delay":{{"up":1,"max":{value}}}}}"#),
        "up" | "down" => format!(r#""value":{{}},"action":{{"delay":{{"{member}":{value}}}}}"#),
        _ => format!(r#""value":{{}},"action":{{"repeat":{{"enabled":true,"{member}":{value}}}}}"#),
    };
    format!(r#"{member},"match":{{"on":"chart"}}"#)
}

#[test]
fn numbers_of_a_payload_are_i32() {
    for (member, value, text) in [
        ("after", "-2147483648", "-2147483648s"),
        ("after", "2147483647", "2147483647s"),
        ("before", "-2147483648", "at -2147483648s"),
        ("before", "2147483647", "at 2147483647s"),
        ("up", "-2147483648", "-2147483648s"),
        ("up", "2147483647", "2147483647s"),
        ("down", "-2147483648", "down -2147483648s"),
        ("down", "2147483647", "down 2147483647s"),
        ("max", "-2147483648", "max -2147483648s"),
        ("max", "2147483647", "max 2147483647s"),
        ("warning", "0", " off"),
        ("warning", "2147483647", "warning 2147483647s"),
        ("critical", "0", " off"),
        ("critical", "2147483647", "critical 2147483647s"),
        ("after", "1.5", "1s"),
        ("after", "true", "1s"),
        ("up", "-1.5", "-1s"),
        ("warning", "1.5", "warning 1s"),
        ("warning", "true", "warning 1s"),
        ("warning", "null", " off"),
    ] {
        let file = convert(&[&config_with(member, value)]).expect(member);
        assert!(file.contains(text), "{member} {value}: {file}");
    }
    for (member, value, line) in [
        ("after", "null", "lookup"),
        ("up", "false", "delay"),
        ("up", "null", "delay"),
    ] {
        let file = convert(&[&config_with(member, value)]).expect(member);
        assert!(!file.contains(line), "{member} {value}: {file}");
    }
}

#[test]
fn numbers_of_a_payload_that_are_out_of_range() {
    let first = config_with("up", "1");
    let refuse = |member: &str, value: &str| {
        let config = config_with(member, value);
        for rules in [&[&*config][..], &[&first, &config]] {
            let error = convert(rules).expect_err(member);
            let is_clear = error.contains(member) && error.contains("range");
            assert!(is_clear, "{member} {value}: {error}");
        }
    };
    for member in [
        "after", "before", "up", "down", "max", "warning", "critical",
    ] {
        let below = match member {
            "warning" | "critical" => "-1",
            _ => "-2147483649",
        };
        for number in ["2147483648", below] {
            refuse(member, number);
            refuse(member, &format!(r#""{number}""#));
            refuse(member, &format!("{number}.0"));
        }
    }
}

#[test]
fn multipliers_of_a_payload_are_finite() {
    let convert = |multiplier: &str| {
        convert(&[&format!(
            r#""value":{{}},"action":{{"delay":{{"up":1,"down":0,"max":10,"multiplier":{multiplier}}}}},"match":{{"on":"chart"}}"#
        )])
    };
    for multiplier in [
        "0",
        "-1",
        "0.5",
        "9223372036854775807",
        "-9223372036854775808",
        "3.4028234663852886e38",
    ] {
        convert(multiplier).expect(multiplier);
    }
    for multiplier in ["3.4028236e38", "1e100", r#""nan""#, r#""inf""#, "null"] {
        let error = convert(multiplier).expect_err(multiplier);
        assert!(error.contains("multiplier"), "{multiplier}: {error}");
    }
}

/// A payload with all that a new alert must have.
fn complete(rules: &[(&str, &str, &str)]) -> String {
    let rules = rules.iter().map(|(on, warning, action)| {
        format!(
            r#"{{"enabled":true,"type":"template","config":{{
                "match":{{"on":"{on}","host_labels":"*","instance_labels":"*"}},
                "value":{{"database_lookup":{{"after":-600,"before":0,"time_group":"average","dims_group":"sum",
                    "data_source":"samples","options":[],"dimensions":""}},"update_every":60}},
                "conditions":{{"warning_condition":"{warning}","critical_condition":""}}{action}}}}}"#
        )
    });
    let rules = rules.collect::<Vec<_>>().join(",");
    format!(r#"{{"format_version":1,"name":"unittest","rules":[{rules}]}}"#)
}

/// It would match every chart.
#[test]
fn a_payload_must_say_what_it_is_on() {
    let (good, bad) = (("system.cpu", "$this>1", ""), ("", "$this>1", ""));
    for rules in [&[bad][..], &[good, bad]] {
        let error = read(&complete(rules), Need::Required, PROGRAM).expect_err("an empty `on`");
        assert!(error.contains("cannot be empty"), "{error}");
    }
}

#[test]
fn an_expression_that_is_refused_is_in_the_error() {
    let payload = complete(&[("system.cpu", "unittest-rejection-detail(", "")]);
    let error = read(&payload, Need::Required, PROGRAM).expect_err("no expression");
    assert!(error.contains("unittest-rejection-detail"), "{error}");
}

#[test]
fn a_payload_cannot_choose_the_program() {
    const CUSTOM: &str = "/usr/bin/unittest-custom-notifier";
    let own = std::str::from_utf8(PROGRAM.own).expect("a text");
    for (first, second, is_saved, is_accepted) in [
        (None, None, false, true),
        (Some(""), Some(""), false, true),
        (Some(own), Some(own), false, true),
        (Some(CUSTOM), None, false, false),
        (Some(own), Some(CUSTOM), false, false),
        (Some(CUSTOM), None, true, true),
        (None, Some(CUSTOM), true, true),
    ] {
        let [a, b] = [first, second].map(|program| {
            let execute = program.map_or(String::new(), |p| format!(r#""execute":"{p}","#));
            format!(r#","action":{{{execute}"recipient":"sysadmin"}}"#)
        });
        let payload = complete(&[("system.cpu", "$this>1", &a), ("system.cpu", "$this>1", &b)]);
        match read(
            &payload,
            Need::Required,
            Program {
                is_saved,
                ..PROGRAM
            },
        ) {
            Ok(rules) => {
                assert!(is_accepted, "{first:?} {second:?}");
                for rule in rules {
                    assert!(rule.exec.is_empty() || !is_saved && rule.exec == PROGRAM.own);
                }
            }
            Err(error) => {
                assert!(!is_accepted, "{first:?} {second:?}: {error}");
                assert!(error.contains("notification program"), "{error}");
                assert!(!error.contains(CUSTOM), "{error}");
            }
        }
    }
}

/// To the text of a file with `line`, and back. `members` are those of `database_lookup`.
fn check_conversion(members: &str, line: &str, comparison: Comparison, operand: f64) {
    let file = convert(&[&with_lookup(members)]).expect(members);
    assert_eq!(lookup_line(&file), line, "{members}");
    let [definition] = &rules(&file)[..] else {
        panic!("{members}: {file}");
    };
    assert_eq!(definition.validate(), Ok(()), "{file}");

    let lookup = &definition.lookup;
    let (group, rest) = line.split_once('(').expect("a condition or a number");
    let (condition, _) = rest.split_once(')').expect("the end of it");
    let condition = if lookup.group.has_condition() {
        condition
    } else {
        ""
    };
    assert_eq!(lookup.group.name(), group, "{file}");
    assert_eq!(lookup.condition, condition.as_bytes(), "{file}");
    assert_eq!(lookup.comparison, comparison, "{file}");
    assert!(
        is_same(lookup.operand, operand),
        "{file}: {}",
        lookup.operand
    );
}

#[test]
fn conditions_from_a_payload_to_a_file_and_back() {
    for (members, line, comparison, operand) in [
        (
            r#""time_group":"percentage-of-time","time_group_condition":">=","time_group_value":1,"time_group_options":">=1""#,
            "percentage-of-time(>=1) -1m",
            GreaterOrEqual,
            1.0,
        ),
        (
            r#""time_group":"number-of-flaps","time_group_condition":"==","time_group_value":0,"time_group_options":"==gap""#,
            "number-of-flaps(==gap) -1m",
            Equal,
            NAN,
        ),
        (
            r#""time_group":"number-of-times","time_group_condition":"<","time_group_value":0,"time_group_options":"<previous""#,
            "number-of-times(<previous) -1m",
            Less,
            NAN,
        ),
        (
            r#""time_group":"percentage-of-samples","time_group_options":">""#,
            "percentage-of-samples(>) -1m",
            Greater,
            0.0,
        ),
        // payloads from before there were `time_group_options`
        (
            r#""time_group":"countif","time_group_condition":"!=","time_group_value":0"#,
            "percentage-of-samples(!=0.00) -1m",
            NotEqual,
            0.0,
        ),
        (
            r#""time_group":"percentage-of-time","time_group_condition":"!=","time_group_value":null"#,
            "percentage-of-time(!=0.00) -1m",
            NotEqual,
            0.0,
        ),
        (
            r#""time_group":"percentile","time_group_value":95"#,
            "percentile95(95.00) -1m",
            Equal,
            95.0,
        ),
    ] {
        check_conversion(
            &format!(r#""after":-60,{members}"#),
            line,
            comparison,
            operand,
        );
    }
}

/// What the API tells about an alert goes back to the configuration page. An empty condition decides, a missing one does not.
#[test]
fn conditions_from_the_api_to_a_file_and_back() {
    let rest = r#""after":-86400,"before":0,"dims_group":"sum","data_source":"samples","dimensions":null,"options":[]"#;
    for (members, line, comparison, operand) in [
        (
            r#""time_group":"percentage-of-time","time_group_condition":"=","time_group_value":null,"time_group_options":"==gap""#,
            "percentage-of-time(==gap) -24h",
            Equal,
            NAN,
        ),
        (
            r#""time_group":"countif","time_group_condition":"!=","time_group_value":2"#,
            "percentage-of-samples(!=2.00) -24h",
            NotEqual,
            2.0,
        ),
        (
            r#""time_group":"countif","time_group_condition":"!=","time_group_value":2,"time_group_options":"""#,
            "percentage-of-samples(=0.00) -24h",
            Equal,
            0.0,
        ),
        (
            r#""time_group":"countif","time_group_condition":"!=","time_group_value":2,"time_group_options":"   ""#,
            "percentage-of-samples(=0.00) -24h",
            Equal,
            0.0,
        ),
    ] {
        check_conversion(&format!("{members},{rest}"), line, comparison, operand);
    }
}

#[test]
fn a_new_alert_needs_a_condition_in_one_of_two_ways() {
    let read = |members: &str| {
        let config = format!(
            r#""value":{{"update_every":1,"database_lookup":{{"after":-60,"before":0,"time_group":"percentage-of-time",{members}
                "dims_group":"sum","data_source":"samples","options":[],"dimensions":"*"}}}},
                "match":{{"on":"chart","host_labels":"*","instance_labels":"*"}}"#
        );
        read(&payload(&[&config]), Need::Required, PROGRAM)
    };
    for members in [
        r#""time_group_options":">","#,
        r#""time_group_options":"   ","#,
        r#""time_group_condition":"!=","time_group_value":2,"#,
    ] {
        let rules = read(members).expect(members);
        assert_eq!(rules[0].validate(), Ok(()), "{members}");
    }
    let error = read("").expect_err("no condition");
    assert!(
        error.contains("time_group_condition") || error.contains("time_group_value"),
        "{error}"
    );
}

#[test]
fn conditions_of_a_payload_that_are_refused() {
    for condition in [
        "{}",
        "[]",
        "1",
        "true",
        "null",
        r#""\u0000>1""#,
        r#"">\u00001""#,
        r#"">1\u0000""#,
    ] {
        let members = format!(
            r#""after":-60,"time_group":"percentage-of-time","time_group_options":{condition}"#
        );
        let error = convert(&[&with_lookup(&members)]).expect_err(condition);
        assert!(error.contains("time_group_options"), "{condition}: {error}");
    }
}

/// They would end the line of the file.
#[test]
fn line_ends_in_a_condition_become_spaces() {
    for condition in [r">\n1", r">\r\n\t 1", r">\t  1"] {
        let members = format!(
            r#""after":-60,"time_group":"percentage-of-time","time_group_options":"{condition}""#
        );
        check_conversion(&members, "percentage-of-time(> 1) -1m", Greater, 1.0);
    }
}

#[test]
fn spaces_around_a_condition_of_a_payload_are_lost() {
    for spaces in [&" ".repeat(511), r"\t"] {
        let members = format!(
            r#""after":-60,"time_group":"percentage-of-time","time_group_condition":">=","time_group_value":1,"time_group_options":"{spaces}>=1{spaces}""#
        );
        let rules = read(&payload(&[&with_lookup(&members)]), Need::Optional, PROGRAM);
        assert_eq!(rules.expect("a rule")[0].lookup.condition, b">=1");
        check_conversion(&members, "percentage-of-time(>=1) -1m", GreaterOrEqual, 1.0);
    }
}

/// json-c reads the comments after the value too, and nothing else.
#[test]
fn text_after_a_payload() {
    let error_with = |after: &str| {
        let text = payload(&[&with_lookup(r#""after":-1"#)]) + after;
        read(&text, Need::Optional, PROGRAM).err()
    };
    for after in ["", " x", " // z\n", "/* **/ */ x", "\n", "\0"] {
        assert_eq!(error_with(after), None, "{after:?}");
    }
    let refused = |why: &str| Some(format!("failed to parse json payload: {why}"));
    for after in ["//", " // z", "/*", "/", "/* */ /"] {
        assert_eq!(error_with(after), refused("continue"), "{after:?}");
    }
    assert_eq!(error_with(" /x"), refused("expected comment"));
}
