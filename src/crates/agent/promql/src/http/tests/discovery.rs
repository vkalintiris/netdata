// SPDX-License-Identifier: GPL-3.0-or-later
//! Series, labels, descriptions and statistics.

use super::*;

#[test]
fn discovery_answers_are_sorted_and_limited() {
    let mut store = stored(3);
    store.provider.series.reverse();
    let row = |instance| {
        format!(r#"{{"__name__":"counter_total","instance":"{instance}","job":"worker"}}"#)
    };
    let truncated = r#","warnings":["results truncated due to limit"]"#;
    for (url, data, notes) in [
        ("labels", r#""__name__","instance","job""#.into(), ""),
        ("labels?limit=1", r#""__name__""#.into(), truncated),
        ("label/instance/values", r#""0","1","2""#.into(), ""),
        ("label/none/values", String::new(), ""),
        (
            "series?match[]=counter_total",
            [row(2), row(1), row(0)].join(","),
            "",
        ),
        (
            "series?match[]=counter_total&match[]=counter_total",
            [row(0), row(1), row(2)].join(","),
            "",
        ),
        // A series that two selectors match is one row.
        (
            r#"series?match[]={instance=~"0|1"}&match[]={instance=~"1|2"}"#,
            [row(0), row(1), row(2)].join(","),
            "",
        ),
        (
            r#"series?match[]={instance="2"}&match[]={instance="1"}&limit=1"#,
            row(1),
            truncated,
        ),
        (
            r#"label/instance/values?match[]={instance="0"}&match[]={instance="2"}"#,
            r#""0","2""#.into(),
            "",
        ),
        ("series?match[]=counter_total&limit=1", row(2), truncated),
        ("series?match[]=other", String::new(), ""),
    ] {
        assert_eq!(
            get(&store, &format!("/api/v1/{url}")),
            (
                200,
                format!(r#"{{"status":"success","data":[{data}]{notes}}}"#)
            ),
            "{url}"
        );
    }
    assert_eq!(store.provider.cursors_opened.get(), 0);
}

#[test]
fn one_selector_reads_one_series_more_than_its_limit() {
    let store = stored(100);
    let opened = || store.provider.series_opened.get();
    for (url, expected) in [
        ("series?match[]=counter_total&limit=2", 3),
        ("series?match[]=counter_total&limit=100", 100),
        ("series?match[]=counter_total&match[]=b&limit=2", 100),
        ("labels?limit=1", 100),
    ] {
        let before = opened();
        assert_eq!(get(&store, &format!("/api/v1/{url}")).0, 200);
        assert_eq!(opened() - before, expected, "{url}");
    }
}

#[test]
fn a_malformed_series_is_an_error_even_if_no_selector_wants_it() {
    let mut store = stored(2);
    store.provider.filters = false;
    let labels = &mut store.provider.series[1].labels;
    labels.push((b"job".to_vec(), b"again".to_vec()));
    for url in [
        r#"series?match[]={instance="0"}"#,
        r#"labels?match[]={instance="0"}"#,
        r#"query?query=counter_total{instance="0"}&time=1"#,
    ] {
        assert_eq!(
            get(&store, &format!("/api/v1/{url}")),
            (
                422,
                error("execution", "label names are not unique and sorted")
            ),
            "{url}"
        );
    }
}

#[test]
fn descriptions_are_grouped_by_metric() {
    let mut store = stored(1);
    store.descriptions = vec![
        ["b", "gauge", "z", ""],
        ["b", "counter", "h&", "By"],
        ["a", "gauge", "h", ""],
        ["a", "gauge", "h", ""],
    ];
    let a = r#""a":[{"type":"gauge","help":"h","unit":""}]"#;
    let b = r#"{"type":"counter","help":"h\u0026","unit":"By"}"#;
    let both = format!(r#""b":[{b},{{"type":"gauge","help":"z","unit":""}}]"#);
    for (query, data) in [
        ("", format!("{a},{both}")),
        ("limit=1", a.into()),
        ("limit=0", String::new()),
        ("limit=-1&limit_per_metric=1", format!(r#"{a},"b":[{b}]"#)),
        ("limit_per_metric=0&metric=b", both.clone()),
    ] {
        assert_eq!(
            get(&store, &format!("/api/v1/metadata?{query}")),
            (200, format!(r#"{{"status":"success","data":{{{data}}}}}"#)),
            "{query}"
        );
    }
}

#[test]
fn statistics_come_on_request() {
    let store = stored(1);
    let url = |stats| format!("/api/v1/query?query=counter_total&time=2&stats={stats}");
    let (_, body) = get(&store, &url("true"));
    for part in [
        r#","stats":{"timings":{"evalTotalTime":"#,
        r#","samples":{"totalQueryableSamples":1,"peakSamples":1}}}}"#,
    ] {
        assert!(body.contains(part), "{body}");
    }
    let (_, body) = get(&store, &url("all"));
    for part in [
        r#","netdata":{"snapshot":"evaluation-before-output-commit","samplesRead":1,"#,
        r#","storage":{"tiers":[{"pageEncounters":0,"points":0},"#,
        r#","selection":{"contextsVisited":0,"#,
        r#","readersOpened":0}}}}}"#,
    ] {
        assert!(body.contains(part), "{body}");
    }
    let (_, body) = get(&store, &url("yes"));
    assert!(
        body.ends_with(r#"}},"warnings":["value \"yes\" for parameter \"stats\" is deprecated and will be rejected in the next major release, use \"true\" or \"all\""]}"#),
        "{body}"
    );
}
