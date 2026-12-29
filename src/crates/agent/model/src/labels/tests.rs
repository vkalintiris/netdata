// SPDX-License-Identifier: GPL-3.0-or-later
//! Cases of `rrdlabels_unittest`, and results of a program linked with `rrdlabels.c`, `rrdlabels-aggregated.c` and
//! `pattern-array.c` that was given the same input.

use nd_text::{
    json::{JsonOptions, JsonWriter},
    pattern::{PatternMatch, PrefixMode, Separators, SimplePattern, WEB_SEPARATORS},
};

use super::*;

const AUTO: LabelSource = LabelSource::AUTO;
const CONFIG: LabelSource = LabelSource::CONFIG;
const K8S: LabelSource = LabelSource::K8S;
const ACLK: LabelSource = LabelSource::ACLK;
const PINNED: LabelSource = CONFIG.union(LabelSource::DONT_DELETE);

fn set(list: &[(&str, &str)]) -> Labels {
    with(
        &list
            .iter()
            .map(|&(n, v)| (n, v, CONFIG))
            .collect::<Vec<_>>(),
    )
}

fn with(list: &[(&str, &str, LabelSource)]) -> Labels {
    let mut labels = Labels::default();
    for &(name, value, source) in list {
        labels.add(name, value, source);
    }
    labels
}

fn pairs(labels: &Labels) -> Vec<(&str, &str)> {
    labels.iter().map(|l| (&*l.name, &*l.value)).collect()
}

fn source(labels: &Labels, name: &str) -> Option<LabelSource> {
    labels.iter().find(|l| &*l.name == name).map(|l| l.source)
}

/// Runs `change` and checks that its answer and the version agree.
fn changes(labels: &mut Labels, change: impl FnOnce(&mut Labels) -> bool) -> bool {
    let before = labels.version();
    let changed = change(labels);
    assert_eq!(changed, labels.version() > before);
    changed
}

#[test]
fn add_sanitizes_as_c_does() {
    let cases: &[(&str, &str, &str, &str)] = &[
        ("tag", "", "tag", "[none]"),
        ("  my tag ", "  hello   world   ", "my_tag", "hello world"),
        ("a=b:c@d", "a=b;c,d\\e\"f", "a_b_c_d", "a:b:c.d/e_f"),
        ("Ελ", " Ελλάδα ", "__", ""),
        ("n", "a 𩸽 b", "n", "a 𩸽 b"),
    ];
    for &(name, value, clean_name, clean_value) in cases {
        let labels = set(&[(name, value)]);
        if clean_value.is_empty() {
            // a name of underscores only is refused
            assert!(labels.is_empty(), "{name:?}");
        } else {
            assert_eq!(pairs(&labels), [(clean_name, clean_value)], "{name:?}");
        }
    }

    let mut labels = Labels::default();
    assert!(labels.add("k", b"AB\xc3\x28CD", CONFIG));
    assert_eq!(labels.get("k").map(|v| &**v), Some("ABc3(CD"));
    assert!(!labels.add("___", "v", CONFIG));
    assert!(labels.add("n".repeat(300), "v".repeat(900), CONFIG));
    let long = labels.iter().last().map(|l| (l.name.len(), l.value.len()));
    assert_eq!(long, Some((199, 799)));
    assert_eq!(labels.version(), 2);
}

#[test]
fn add_pair_splits_as_c_does() {
    let cases: &[(&str, &str, &str)] = &[
        ("tag=value", "tag", "value"),
        ("tag:value", "tag", "value"),
        ("   tag   = \t value \r\n", "tag", "value"),
        ("   t   a   g   = value", "t_a_g", "value"),
        ("tag=:value", "tag", ":value"),
        ("tag::value", "tag", ":value"),
        ("   tag   :   :value ", "tag", ":value"),
        ("tag:5", "tag", "5"),
        ("tag", "tag", "[none]"),
        ("tag:", "tag", "[none]"),
        ("tag:\"\"", "tag", "[none]"),
        ("tag:''", "tag", "[none]"),
        ("tag:\r\n", "tag", "[none]"),
        ("tag\r\n", "tag", "[none]"),
        ("tag: country:Ελλάδα", "tag", "country:Ελλάδα"),
        ("\"tag\": \"country:Ελλάδα\"", "tag", "country:Ελλάδα"),
        ("\"tag\": country:\"Ελλάδα\"", "tag", "country:Ελλάδα"),
        (
            "\"tag=1\" = country:\"Gre\\\"ece\"",
            "tag_1",
            "country:Gre_ece",
        ),
        (
            "\t'LA\\'B:EL'\t=\tcountry:\"World\":\"Europe\":\"Greece\"",
            "LA_B_EL",
            "country:World:Europe:Greece",
        ),
        (
            "\t'LA\\'B:EL'\t=\tcountry\\\"World\"\\\"Europe\"\\\"Greece\"",
            "LA_B_EL",
            "country/World/Europe/Greece",
        ),
        ("tag=\"1.2.3.4\"", "tag", "1.2.3.4"),
        ("'a=b':c", "a_b", "c"),
    ];
    for &(text, name, value) in cases {
        let mut labels = Labels::default();
        assert!(labels.add_pair(text, CONFIG), "{text:?}");
        assert_eq!(pairs(&labels), [(name, value)], "{text:?}");
    }
    let mut labels = Labels::default();
    assert!(!labels.add_pair("=value", CONFIG));
    assert!(!labels.add_pair("", CONFIG));
}

#[test]
fn the_version_grows_only_with_visible_changes() {
    let mut labels = Labels::default();
    assert!(changes(&mut labels, |l| l.add("k1", "v1", CONFIG)));
    assert!(!changes(&mut labels, |l| l.add("k1", "v1", CONFIG)));
    assert!(changes(&mut labels, |l| l.add("k1", "v1", ACLK)));
    assert!(!changes(&mut labels, |l| l.add(
        "k1",
        "v1",
        ACLK | LabelSource::DONT_DELETE
    )));
    assert!(!changes(&mut labels, |l| l.add("k1", "v1", ACLK)));
    assert!(changes(&mut labels, |l| l.add("k1", "v2", CONFIG)));
    assert!(changes(&mut labels, |l| l.add("k2", "v2", CONFIG)));
    assert_eq!(labels.len(), 2);

    assert!(!changes(&mut labels, |l| l.remove("k3")));
    assert!(changes(&mut labels, |l| l.remove("k1")));
    assert!(changes(&mut labels, Labels::clear));
    assert!(!changes(&mut labels, Labels::clear));

    // the marks of C do not come in
    labels.add("k", "v", LabelSource::from_bits_retain(2 | 3 << 30));
    assert_eq!(source(&labels, "k"), Some(CONFIG));
}

#[test]
fn merge_keeps_the_rest_and_takes_the_sources() {
    let mut labels = with(&[("key1", "value1", PINNED), ("key4", "value4", CONFIG)]);
    let other = with(&[("key0", "value0", CONFIG), ("key1", "value2", AUTO)]);
    assert!(changes(&mut labels, |l| l.merge(&other)));
    assert_eq!(
        pairs(&labels),
        [("key0", "value0"), ("key1", "value2"), ("key4", "value4")]
    );
    assert_eq!(source(&labels, "key1"), Some(AUTO));
    assert!(!changes(&mut labels, |l| l.merge(&other)));
}

#[test]
fn replace_all_keeps_pinned_labels_and_old_sources() {
    let mut labels = Labels::default();
    assert!(!changes(&mut labels, |l| l.replace_all(&Labels::default())));
    let mut new = set(&[("k1", "v1"), ("k2", "v2")]);
    assert!(changes(&mut labels, |l| l.replace_all(&new)));
    assert!(!changes(&mut labels, |l| l.replace_all(&new)));

    new.add("k1", "v1", ACLK);
    assert!(!changes(&mut labels, |l| l.replace_all(&new)));
    assert_eq!(source(&labels, "k1"), Some(CONFIG));

    assert!(changes(&mut labels, |l| l.replace_all(&set(&[("k1", "v1")]))));
    assert_eq!(pairs(&labels), [("k1", "v1")]);

    let mut labels = with(&[("k1", "v1", PINNED), ("k2", "v2", PINNED)]);
    assert!(!changes(&mut labels, |l| l.replace_all(&Labels::default())));
    assert!(changes(&mut labels, |l| l.replace_all(&set(&[("k1", "v3")]))));
    assert_eq!(pairs(&labels), [("k1", "v3"), ("k2", "v2")]);
    assert_eq!(source(&labels, "k1"), Some(CONFIG));
}

#[test]
fn replace_subset_touches_only_what_it_owns() {
    let owns = |name: &str, _| name.starts_with("_system_");
    let mut labels = set(&[
        ("custom", "keep"),
        ("_stream_egress_iface", "eth1"),
        ("_system_ram", "1024"),
        ("_system_iface", "eth0"),
    ]);
    let mut new = set(&[("_system_ram", "2048"), ("custom", "must-not-replace")]);
    assert!(changes(&mut labels, |l| l.replace_subset(&new, owns)));
    assert_eq!(
        pairs(&labels),
        [
            ("_stream_egress_iface", "eth1"),
            ("_system_ram", "2048"),
            ("custom", "keep")
        ]
    );
    assert!(!changes(&mut labels, |l| l.replace_subset(&new, owns)));
    new.add("_system_ram", "2048", AUTO);
    assert!(changes(&mut labels, |l| l.replace_subset(&new, owns)));
    assert_eq!(source(&labels, "_system_ram"), Some(AUTO));
    assert!(changes(&mut labels, |l| l.replace_subset(&Labels::default(), owns)));
    assert_eq!(labels.len(), 2);
}

#[test]
fn a_cycle_of_streamed_labels() {
    let start = set(&[("k1", "v1"), ("k2", "v2")]);
    let cycle = |list: &[(&str, &str)]| {
        let mut labels = start.clone();
        (changes(&mut labels, |l| l.commit(&set(list))), labels)
    };
    assert!(!cycle(&[("k1", "v1"), ("k2", "v2")]).0);
    assert!(cycle(&[("k1", "v1"), ("k2", "v2"), ("k3", "v3")]).0);
    assert!(cycle(&[("k1", "v1")]).0);
    assert!(cycle(&[("k1", "v1"), ("k2", "new")]).0);
    assert_eq!(pairs(&cycle(&[]).1), []);

    // a source alone is a change, and a pinned label stays pinned when the stream names it
    let mut labels = with(&[("_collect_plugin", "p", AUTO | LabelSource::DONT_DELETE)]);
    assert!(changes(&mut labels, |l| l.commit(&set(&[("_collect_plugin", "p")]))));
    assert_eq!(source(&labels, "_collect_plugin"), Some(PINNED));
    assert!(!changes(&mut labels, |l| l.commit(&Labels::default())));
    assert_eq!(labels.len(), 1);
}

#[test]
fn a_reload_keeps_what_its_loaders_did_not_produce() {
    // k8s labels stay when their loader failed, as `reload_host_labels()` asks
    let mut labels = with(&[
        ("cfg", "cv", CONFIG),
        ("pod", "kv", AUTO | K8S),
        ("gone", "v", CONFIG),
    ]);
    let new = with(&[("cfg", "cv", CONFIG)]);
    assert!(changes(&mut labels, |l| l
        .replace_subset(&new, |_, source| !source.contains(K8S))));
    assert_eq!(pairs(&labels), [("cfg", "cv"), ("pod", "kv")]);
}

#[test]
fn common_labels_have_the_same_name_and_value() {
    let a = set(&[("k1", "v1"), ("k2", "v2"), ("k3", "v3")]);
    let b = set(&[("k1", "v1"), ("k2", "other"), ("k4", "v4")]);
    assert_eq!((a.common_count(&b), b.common_count(&a)), (1, 1));
    assert_eq!(a.common_count(&a), 3);
}

/// `rrdlabels_match_simple_pattern()`, which only the unit test of C still uses.
fn matches_text(labels: &Labels, text: &str) -> bool {
    let pattern = SimplePattern::new(
        text,
        Separators::Set(" ,|\t\r\n\x0c\x0b"),
        PrefixMode::Exact,
        true,
    );
    let verdict = match text.chars().find(|c| matches!(c, '=' | ':')) {
        Some(separator) => labels.match_pairs(&pattern, separator),
        None => labels.match_names(&pattern),
    };
    verdict == PatternMatch::Positive
}

#[test]
fn patterns_match_as_in_c() {
    let labels = set(&[("tag1", "value1"), ("tag2", "value2"), ("tag3", "value3")]);
    let cases = [
        ("*", true),
        ("tag", false),
        ("tag*", true),
        ("*1", true),
        ("value*", false),
        ("*=value*", true),
        ("*:value*", true),
        ("*2", true),
        ("*2 *3", true),
        ("!tag3 *2", true),
        ("tag1 tag2", true),
        ("tag1tag2", false),
        ("invalid1 invalid2 tag3", true),
        ("!tag1 tag4", false),
        ("tag1=value1", true),
        ("tag1=value2", false),
        ("tag*=value*", true),
        ("!tag*=value*", false),
        ("!tag2=something2 tag2=*2", true),
        ("tag1 tag2=x", true),
        ("tag1 tag2:x", true),
        ("tag4 tag2=x", false),
        ("!tag1=value1 tag1", false),
        ("!tag1=value9 tag1", true),
        ("tag1 !tag1=value1", false),
        ("tag1 !tag1=value9", true),
        ("!tag1:value1 tag1", false),
        ("tag1 !tag1:value1", false),
    ];
    for (pattern, expected) in cases {
        assert_eq!(matches_text(&labels, pattern), expected, "{pattern:?}");
    }
}

fn sample() -> Labels {
    set(&[
        ("_m", "v"),
        ("k8s_ns", "default"),
        ("key", "a:b"),
        ("tag1", "value1"),
        ("tag2", "x y"),
    ])
}

#[test]
fn verdicts_are_those_of_c() {
    use PatternMatch::{Negative, NotMatched, Positive};
    let web = |text| {
        SimplePattern::new(
            text,
            Separators::Set(WEB_SEPARATORS),
            PrefixMode::Exact,
            true,
        )
    };
    let names = [
        ("tag*", Positive),
        ("!tag1|key", Positive),
        ("value1", NotMatched),
        ("!*", NotMatched),
    ];
    for (text, expected) in names {
        assert_eq!(sample().match_names(&web(text)), expected, "{text:?}");
    }
    let with_values = [
        ("tag1:value1", ':', Positive),
        ("tag1=value1", '=', Positive),
        ("tag1:val*", ':', Positive),
        ("!tag1:value1|tag1", ':', Negative),
        ("!k8s_ns:*|*:v", ':', Positive),
        ("tag2:x y", ':', Positive),
        ("key:a:b", ':', Positive),
        ("*:default", ':', Positive),
        ("k8s_ns", ':', Positive),
        ("tag*:*e1", ':', Positive),
        ("zz:1|_m:v", ':', Positive),
        ("tag1:value2", ':', NotMatched),
    ];
    for (text, separator, expected) in with_values {
        assert_eq!(
            sample().match_pairs(&web(text), separator),
            expected,
            "{text:?}"
        );
    }
}

#[test]
fn the_filter_of_queries() {
    let matches = |list| LabelFilter::new(list).is_none_or(|f| f.matches(&sample()));
    // as C
    let same = [
        ("tag1:value1", true),
        ("tag1:value2|tag1:value1", true),
        ("tag1:value1|k8s_ns:default", true),
        ("tag1:value1,k8s_ns:other", false),
        ("nokey:x", false),
        ("key:a:b", true),
        ("tag1", true),
        ("tag1:value2|junk|k8s_ns:default", false),
        ("tag1:value1|junk|k8s_ns:other", true),
        ("tag2:x\\ y", true),
        ("", true),
        ("*", true),
    ];
    for (list, expected) in same {
        assert_eq!(matches(list), expected, "{list:?}");
    }
    // C loses the `!` and the `*` of these words, and answers the opposite
    let fixed = [
        ("!tag1:value1", false),
        ("tag1:val*", true),
        ("tag1:*", true),
        ("!tag1:value1|tag1:*", false),
        ("!tag1:other|tag1:*", true),
    ];
    for (list, expected) in fixed {
        assert_eq!(matches(list), expected, "{list:?}");
    }
    assert!(
        !LabelFilter::new("tag1:value1")
            .expect("a filter")
            .matches(&Labels::default())
    );
}

fn json(summary: &LabelSummary, limit: usize) -> String {
    let mut writer = JsonWriter::new(JsonOptions {
        minify: true,
        ..Default::default()
    });
    summary.write_json(&mut writer, "labels", limit);
    String::from_utf8_lossy(&writer.finalize()).into_owned()
}

#[test]
fn summaries_and_their_limit() {
    let mut first = LabelSummary::default();
    assert!(first.is_empty());
    first.add(&set(&[("a", "1"), ("b", "x"), ("c", "3")]));
    let mut second = LabelSummary::default();
    second.add(&set(&[("a", "2"), ("b", "x"), ("c", "4")]));
    first.merge(&second);

    let all = r#"{"labels":{"a":["1","2"],"b":["x"],"c":["3","4"]}}"#;
    for limit in [0, 2, 3] {
        assert_eq!(json(&first, limit), all);
    }
    assert_eq!(
        json(&first, 1),
        r#"{"labels":{"a":["... 2 values more"],"b":["x"],"c":["... 2 values more"]}}"#
    );
    first.add(&set(&[("a", "3")]));
    assert!(json(&first, 2).contains(r#""a":["1","... 2 values more"]"#));
}

#[test]
fn search_looks_at_names_and_values() {
    let cases = [
        ("tag", r#""tag1":["value1"],"tag2":["x y"]"#, 2),
        ("VAL", r#""tag1":["value1"]"#, 1),
        ("1|2", r#""tag1":["value1"],"tag2":["x y"]"#, 3),
        ("!tag1|value", r#""tag1":["value1"]"#, 1),
        ("zz", "", 0),
    ];
    for (text, expected, matches) in cases {
        let pattern = SimplePattern::new(text, Separators::Set("|"), PrefixMode::Substring, false);
        let mut found = LabelSummary::default();
        assert_eq!(sample().search(&pattern, &mut found), matches, "{text:?}");
        assert_eq!(found.is_empty(), expected.is_empty());
        assert_eq!(json(&found, 0), format!(r#"{{"labels":{{{expected}}}}}"#));
    }
}

#[test]
fn labels_write_themselves_as_members() {
    let mut writer = JsonWriter::new(JsonOptions {
        minify: true,
        ..Default::default()
    });
    set(&[("b", "2"), ("a", "1")]).write_json(&mut writer);
    assert_eq!(writer.finalize(), br#"{"a":"1","b":"2"}"#);
}

#[test]
fn a_label_that_must_stay_does_so_after_a_new_value() {
    let mut labels = Labels::default();
    labels.add(
        "_collect_plugin",
        "p",
        LabelSource::AUTO | LabelSource::DONT_DELETE,
    );
    let mut streamed = Labels::default();
    streamed.add("_collect_plugin", "q", LabelSource::AUTO);
    assert!(labels.commit(&streamed));
    assert!(!labels.commit(&Labels::default()));
    assert_eq!(labels.get("_collect_plugin").map(|v| &**v), Some("q"));
}
