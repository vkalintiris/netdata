// SPDX-License-Identifier: GPL-3.0-or-later
//! The body of an answer, also one that fails while it is written.

use super::*;

#[test]
fn query_results_have_the_shape_of_prometheus() {
    let store = stored(2);
    for (url, data) in [
        (
            "query?query=counter_total&time=2.5",
            r#""resultType":"vector","result":[{"metric":{"__name__":"counter_total","instance":"0","job":"worker"},"value":[2.500,"2"]},{"metric":{"__name__":"counter_total","instance":"1","job":"worker"},"value":[2.500,"2"]}]"#,
        ),
        (
            "query?query=absent_total&time=2",
            r#""resultType":"vector","result":[]"#,
        ),
        // Less than a millisecond is no time to look back.
        (
            "query?query=counter_total&time=2&lookback_delta=0.0005",
            r#""resultType":"vector","result":[]"#,
        ),
        (
            r#"query?query=counter_total{instance="1"}[2s]&time=3"#,
            r#""resultType":"matrix","result":[{"metric":{"__name__":"counter_total","instance":"1","job":"worker"},"values":[[2,"2"],[3,"3"]]}]"#,
        ),
        (
            "query?query=1/3&time=0.1",
            r#""resultType":"scalar","result":[0.1,"0.3333333333333333"]"#,
        ),
        (
            r#"query?query="a<\b\u2028\""&time=1"#,
            r#""resultType":"string","result":[1,"a\u003c\b\u2028\""]"#,
        ),
        (
            "query_range?query=sum(counter_total)&start=1&end=2&step=0.5",
            r#""resultType":"matrix","result":[{"metric":{},"values":[[1,"2"],[1.500,"2"],[2,"4"]]}]"#,
        ),
    ] {
        let (code, body) = get(&store, &format!("/api/v1/{url}"));
        assert_eq!(
            (code, body),
            (200, format!(r#"{{"status":"success","data":{{{data}}}}}"#)),
            "{url}"
        );
    }
}

#[test]
fn a_matrix_is_sorted_and_its_limit_keeps_the_first_series() {
    let mut store = stored(3);
    store.provider.series.reverse();
    // The evaluation goes step by step, so the points of the series alternate.
    let url = "/api/v1/query_range?query=counter_total&start=1&end=2&step=1&limit=2";
    let row = |instance| {
        format!(
            r#"{{"metric":{{"__name__":"counter_total","instance":"{instance}","job":"worker"}},"values":[[1,"1"],[2,"2"]]}}"#
        )
    };
    let (code, body) = get(&store, url);
    assert_eq!(code, 200);
    assert_eq!(
        body,
        format!(
            r#"{{"status":"success","data":{{"resultType":"matrix","result":[{},{}]}},"warnings":["results truncated due to limit"]}}"#,
            row(0),
            row(1)
        )
    );
}

#[test]
fn a_histogram_shows_its_buckets_that_are_not_empty() {
    fn histogram(index: usize) -> Sample {
        Sample {
            value: Value::Histogram(FloatHistogram {
                count: 6.0,
                sum: 5.5,
                zero_count: 1.0,
                zero_threshold: 0.5,
                positive_spans: Some(vec![Span {
                    offset: 0,
                    length: 3,
                }]),
                positive_buckets: Some(vec![2.0, 0.0, 3.0]),
                ..FloatHistogram::default()
            }),
            ..counter(index)
        }
    }

    let mut store = stored(1);
    store.provider.series[0].sample = histogram;
    let (code, body) = get(&store, "/api/v1/query?query=counter_total&time=1");
    assert_eq!(code, 200);
    assert_eq!(
        body,
        r#"{"status":"success","data":{"resultType":"vector","result":[{"metric":{"__name__":"counter_total","instance":"0","job":"worker"},"histogram":[1,{"count":"6","sum":"5.5","buckets":[[3,"-0.5","0.5","1"],[0,"0.5","1","2"],[0,"2","4","3"]]}]}]}}"#
    );
}

#[test]
fn series_that_a_late_rename_joins_become_one() {
    fn around(index: usize) -> Sample {
        Sample {
            time_ms: [1000, 2000, 7000, 8000][index],
            ..counter(index)
        }
    }

    fn between(index: usize) -> Sample {
        counter(index + 3)
    }

    // The query knows only at its end whose name goes: a name written for instance 0 would stay for all that
    // have the same labels then. So it is the answer that joins the series.
    let url = r#"/api/v1/query_range?query=label_join(label_replace(sum_over_time({job="worker"}[1s]), "__name__", "counter_total", "instance", "0"), "instance", "", "none")&start=1&end=8&step=1&limit=1"#;
    let mut request = request(url);
    request.settings.delayed_name_removal = true;
    for (second, count, code, answer) in [
        (
            between as fn(usize) -> Sample,
            2,
            200,
            r#"{"status":"success","data":{"resultType":"matrix","result":[{"metric":{"job":"worker"},"values":[[1,"1"],[2,"2"],[4,"4"],[5,"5"],[7,"3"],[8,"4"]]}]}}"#.to_owned(),
        ),
        (
            around,
            4,
            422,
            error("execution", "vector cannot contain metrics with the same labelset"),
        ),
    ] {
        let mut store = stored(3);
        store.provider.series[0].count = 0;
        store.provider.series[1].count = 4;
        store.provider.series[1].sample = around;
        store.provider.series[2].labels[0].1 = b"other_total".to_vec();
        store.provider.series[2].count = count;
        store.provider.series[2].sample = second;
        // The limit counts what is left after the join.
        assert_eq!(
            answer_with(&store, &request, &Control::default()),
            (code, answer)
        );
    }
}

#[test]
fn a_label_without_a_value_is_not_there() {
    // Either the storage or the engine compares the series with the selector.
    for filters in [false, true] {
        let mut store = stored(1);
        store.provider.filters = filters;
        let labels = &mut store.provider.series[0].labels;
        labels.push((b"zone".to_vec(), Vec::new()));
        let row = r#"{"__name__":"counter_total","instance":"0","job":"worker"}"#;
        let vector = |series: &str| format!(r#"{{"resultType":"vector","result":[{series}]}}"#);
        let point = format!(r#"{{"metric":{row},"value":[1,"1"]}}"#);
        for (url, data) in [
            ("labels", r#"["__name__","instance","job"]"#.into()),
            ("label/zone/values", "[]".into()),
            (
                r#"series?match[]={job="worker",zone=""}"#,
                format!("[{row}]"),
            ),
            (r#"series?match[]={job="worker",zone!=""}"#, "[]".into()),
            (r#"series?match[]={job="worker",zone=~".%2B"}"#, "[]".into()),
            (
                r#"query?query=counter_total{zone=""}&time=1"#,
                vector(&point),
            ),
            (r#"query?query=counter_total{zone!=""}&time=1"#, vector("")),
        ] {
            assert_eq!(
                get(&store, &format!("/api/v1/{url}")),
                (200, format!(r#"{{"status":"success","data":{data}}}"#)),
                "{url}"
            );
        }
    }
}

#[test]
fn a_wide_series_keeps_all_its_labels() {
    let mut store = stored(1);
    let labels = &mut store.provider.series[0].labels;
    labels.extend((3..2048).map(|index| (format!("z{index:04}").into_bytes(), b"v".to_vec())));
    labels[2047].1 = vec![b'x'; 70_000];
    let text = |bytes: &[u8]| String::from_utf8(bytes.to_vec()).unwrap();
    let row: Vec<_> = labels
        .iter()
        .map(|(name, value)| format!(r#""{}":"{}""#, text(name), text(value)))
        .collect();
    let row = format!("{{{}}}", row.join(","));
    for (url, data) in [
        ("series?match[]=counter_total", format!("[{row}]")),
        (
            "query?query=counter_total&time=1",
            format!(r#"{{"resultType":"vector","result":[{{"metric":{row},"value":[1,"1"]}}]}}"#),
        ),
    ] {
        let (_, body) = get(&store, &format!("/api/v1/{url}"));
        // A failure would print it all.
        assert!(
            body == format!(r#"{{"status":"success","data":{data}}}"#),
            "{url}"
        );
    }
}

#[test]
fn ten_notes_of_a_kind_are_shown() {
    let mut notes = json::Notes::default();
    for index in 0..12 {
        notes.warnings.push(format!("w{index}").into_bytes());
    }
    notes.infos.push(b"i".into());
    let mut text = Vec::new();
    notes.write(&mut text);
    assert_eq!(
        String::from_utf8(text).unwrap(),
        r#","infos":["i"],"warnings":["w0","w1","w2","w3","w4","w5","w6","w7","w8","w9","2 more warning annotations omitted"]"#
    );
}

#[test]
fn an_answer_that_fails_late_is_replaced_by_the_error() {
    // The statistics come after the series, and the last look at the flag after them.
    let control = Control::default();
    let store = Stored {
        stop: Some(control.clone()),
        ..stored(400)
    };
    let url = request("/api/v1/query?query=counter_total&time=2&stats=all");
    let (code, body) = answer_with(&store, &url, &control);
    assert_eq!(code, 499);
    assert!(
        body.starts_with(r#"{"status":"error","errorType":"canceled","error":"query cancelled","#),
        "{body}"
    );
}

#[test]
fn the_writer_looks_at_the_flag_after_each_window() {
    let control = Control::default();
    let mut writer = json::Writer::default();
    control.cancellation.cancel();
    for (length, stopped) in [(8191, false), (8192, true), (16383, false), (16384, true)] {
        writer.text.resize(length, b' ');
        assert_eq!(writer.step(&control).is_err(), stopped, "{length}");
    }
}
