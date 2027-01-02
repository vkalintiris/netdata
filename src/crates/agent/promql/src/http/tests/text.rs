// SPDX-License-Identifier: GPL-3.0-or-later
//! Strings, label sets, times and values, written as Prometheus writes them.

use super::*;

#[test]
fn strings_are_escaped_as_the_three_encoders_of_prometheus_do() {
    let input = b"\"\\\n\r\t\x08\x0c\x01<>&\x7f\xe2\x80\xa8\xc3\xa9\xff";
    let mut standard = Vec::new();
    json::string(&mut standard, input);
    assert_eq!(
        String::from_utf8(standard).unwrap(),
        "\"\\\"\\\\\\n\\r\\t\\u0008\\u000c\\u0001\\u003c\\u003e\\u0026\x7f\\u2028é\\ufffd\""
    );
    let mut result = Vec::new();
    json::string_result(&mut result, b"\x08\x0c\x01");
    assert_eq!(result, b"\"\\b\\f\\u0001\"");
    let mut labels = Vec::new();
    let label = netdata_promql_engine::storage::LabelRef {
        name: b"a\0",
        value: input,
    };
    json::LabelKey::write(&json::LabelKey::encode(&[label]), &mut labels);
    assert_eq!(
        labels,
        b"{\"a\\u0000\":\"\\\"\\\\\\n\\r\\t\\u0008\\u000c\\u0001<>&\x7f\xe2\x80\xa8\xc3\xa9\xff\"}"
    );
}

#[test]
fn label_keys_have_the_order_of_the_label_sets() {
    let label =
        |name: &'static str, value: &'static str| netdata_promql_engine::storage::LabelRef {
            name: name.as_bytes(),
            value: value.as_bytes(),
        };
    let sets = [
        vec![],
        vec![label("a", "")],
        vec![label("a", ""), label("b", "")],
        vec![label("a", "1")],
        vec![label("a", "1"), label("b", "")],
        vec![label("a", "1\0")],
        vec![label("a", "1\0"), label("b", "")],
        vec![label("a", "1\x01")],
        vec![label("a", "11")],
        vec![label("a\0", "")],
        vec![label("b", "")],
    ];
    let keys: Vec<_> = sets
        .iter()
        .map(|labels| json::LabelKey::encode(labels))
        .collect();
    assert!(keys.is_sorted_by(|a, b| a < b));
}

#[test]
fn sample_times_have_no_or_three_decimals() {
    for (time_ms, expected) in [
        (0, "0"),
        (1000, "1"),
        (1, "0.001"),
        (-1500, "-1.500"),
        (1_700_000_000_010, "1700000000.010"),
        // As Go writes it, because the sign cannot be taken away.
        (i64::MIN, "--9223372036854775.00-808"),
    ] {
        let mut text = Vec::new();
        json::time(&mut text, time_ms);
        assert_eq!(text, expected.as_bytes());
    }
}

#[test]
fn sample_values_have_the_text_of_prometheus() {
    for (value, expected) in [
        (f64::INFINITY, r#""+Inf""#),
        (f64::NEG_INFINITY, r#""-Inf""#),
        (f64::NAN, r#""NaN""#),
        (-0.0, r#""-0""#),
        (5e-324, r#""5e-324""#),
    ] {
        let mut text = Vec::new();
        json::quoted_float(&mut text, value);
        assert_eq!(String::from_utf8(text).unwrap(), expected);
    }
}
