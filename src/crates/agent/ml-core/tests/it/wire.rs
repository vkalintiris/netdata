//! The message against the C code.
//!
//! The golden files come from a C++ harness linked with `ml/ml_kmeans.cc`,
//! `libnetdata/buffer/buffer.c` and json-c 0.18: `ml_kmeans_serialize()` for
//! `encoded_models.txt`, `print_netdata_double()` for `numbers.txt` (bit pattern and text),
//! `buffer_json_member_add_string()` for `escaped_string.txt`, and
//! `ml_kmeans_deserialize()` for `decode_results.txt`, one line per line of
//! `decode_inputs.txt`.

use nd_ml_core::Model;
use nd_ml_core::wire::{
    DecodeError, MessageIds, decode_payload, encode_message, encode_payload, loggable_guid,
};

const GUID: &str = "11111111-2222-3333-4444-555555555555";

fn ids() -> MessageIds<'static> {
    MessageIds {
        machine_guid: GUID,
        chart: "system.cpu",
        dimension: "user",
    }
}

fn payload(model: &str) -> String {
    format!(
        r#"{{"version":"1","machine-guid":"{GUID}","chart":"c","dimension":"d","model":{model}}}"#
    )
}

fn decode(payload: &str) -> Result<Model, DecodeError> {
    decode_payload(payload.as_bytes(), GUID).map(|r| r.model)
}

/// The text of the `model` member of an encoded payload.
fn model_text(model: &Model) -> String {
    let text = encode_payload(ids(), model);
    let (_, model) = text.split_once("\"model\":").unwrap();
    model.strip_suffix('}').unwrap().to_owned()
}

#[test]
fn models_encode_as_in_c() {
    // The values of the harness, in the order it used them.
    let special = [
        0.0,
        -0.0,
        1.0,
        -1.0,
        0.5,
        1e-7,
        4e-8,
        -1e-9,
        0.00000005,
        0.00000015,
        99.99999999,
        -99.99999999,
        123.45678901234,
        1e15 + 0.3,
        1.844_674_407_370_955e18,
        1e19,
        1.23456789e300,
        -5e25,
        1.7976931348623157e308,
        2.2250738585072014e-308,
        f64::NAN,
        f64::INFINITY,
        f64::NEG_INFINITY,
        16.777218,
        3.0000001,
        0.1,
    ];
    let golden = include_str!("../fixtures/encoded_models.txt");
    assert!(!golden.is_empty());
    for (line, expected) in golden.lines().enumerate() {
        let at = line * 14;
        let pick = |i: usize| special[i % special.len()];
        let mut model = Model {
            min_dist: pick(at),
            max_dist: pick(at + 1),
            after: if line == 0 { 0 } else { u32::MAX },
            before: if line == 0 { 1_700_000_000 } else { 7 },
            ..Model::default()
        };
        for (i, value) in model.centers.iter_mut().flatten().enumerate() {
            *value = pick(at + 2 + i);
        }
        assert_eq!(model_text(&model), expected);
    }
}

// the last digit follows from pow() of the C library, and the stored numbers are those of glibc
#[cfg(target_os = "linux")]
#[test]
fn numbers_print_as_in_c() {
    let golden = include_str!("../fixtures/numbers.txt");
    assert!(!golden.is_empty());
    for line in golden.lines() {
        let (bits, expected) = line.split_once(' ').unwrap();
        let value = f64::from_bits(u64::from_str_radix(bits, 16).unwrap());
        let model = Model {
            min_dist: value,
            ..Model::default()
        };
        let text = model_text(&model);
        let printed = text.split("\"min_dist\":").nth(1).unwrap();
        assert_eq!(printed.split(',').next().unwrap(), expected, "{line}");
    }
}

#[test]
fn strings_escape_as_in_c() {
    let mut s: String = (1u8..128).map(char::from).collect();
    s.push_str("\u{e9}\u{1f600}");
    let text = encode_payload(MessageIds { chart: &s, ..ids() }, &Model::default());
    let golden = include_str!("../fixtures/escaped_string.txt");
    let expected = golden
        .strip_prefix("{\"s\":")
        .and_then(|g| g.strip_suffix("}\n"))
        .unwrap();
    assert!(text.contains(&format!("\"chart\":{expected},\"dimension\"")));
}

#[test]
fn model_objects_decode_as_in_c() {
    let inputs = include_str!("../fixtures/decode_inputs.txt");
    let results = include_str!("../fixtures/decode_results.txt");
    assert!(!inputs.is_empty());
    assert_eq!(inputs.lines().count(), results.lines().count());
    for (input, expected) in inputs.lines().zip(results.lines()) {
        // What is not one whole object cannot be put inside a payload.
        let got = match input.strip_suffix(" trailing junk") {
            Some(object) => decode(&format!("{} trailing junk", payload(object))),
            None if input.trim_start().starts_with('{') && input.ends_with('}') => {
                decode(&payload(input))
            }
            None => decode_payload(input.as_bytes(), GUID).map(|r| r.model),
        };
        let got = match got {
            Ok(m) => {
                let bits = |v: f64| {
                    if v.is_nan() {
                        f64::NAN.to_bits()
                    } else {
                        v.to_bits()
                    }
                };
                let mut s = format!(
                    "OK {} {} {:016x} {:016x}",
                    m.after,
                    m.before,
                    bits(m.min_dist),
                    bits(m.max_dist)
                );
                for &v in m.centers.iter().flatten() {
                    s.push_str(&format!(" {:016x}", bits(v)));
                }
                s
            }
            Err(_) => "ERR".to_owned(),
        };
        assert_eq!(got, expected, "{input}");
    }
}

#[test]
fn a_message_round_trips() {
    let model = Model {
        centers: [[1.0, -2.5, 0.0, 3.25, 4.0, 5.0]; 2],
        min_dist: 0.5,
        max_dist: f64::INFINITY,
        after: 3_000_000_000,
        before: 3_000_003_600,
    };
    let message = encode_message(ids(), &model);
    let body = message
        .strip_prefix("JSON ML_MODEL\n")
        .and_then(|m| m.strip_suffix("JSON_PAYLOAD_END\n"))
        .unwrap();
    assert!(body.starts_with(&format!(
        r#"{{"version":"1","machine-guid":"{GUID}","chart":"system.cpu","dimension":"user","model":{{"after":3000000000,"#
    )));

    let received = decode_payload(body.as_bytes(), GUID).unwrap();
    assert_eq!(received.model, model);
    assert_eq!(
        (&received.chart[..], &received.dimension[..]),
        (&b"system.cpu"[..], &b"user"[..])
    );
}

#[test]
fn the_payload_is_checked_in_the_order_of_c() {
    let model = model_text(&Model::default());
    let good = payload(&model);
    let with = |from: &str, to: &str| decode(&good.replacen(from, to, 1)).unwrap_err();

    assert_eq!(decode("").unwrap_err(), DecodeError::Parse);
    assert_eq!(decode("null").unwrap_err(), DecodeError::Parse);
    assert_eq!(decode("[1]").unwrap_err(), DecodeError::Missing("version"));
    assert_eq!(
        with("\"version\":\"1\"", "\"version\":1"),
        DecodeError::WrongType("version")
    );
    assert_eq!(
        with("\"version\":\"1\"", "\"version\":\"2\""),
        DecodeError::Version
    );
    assert_eq!(with("\"chart\"", "\"chrt\""), DecodeError::Missing("chart"));
    assert_eq!(
        with("\"dimension\":\"d\"", "\"dimension\":null"),
        DecodeError::WrongType("dimension")
    );
    assert_eq!(with("\"model\"", "\"modl\""), DecodeError::Missing("model"));
    assert_eq!(
        decode(&payload("3")).unwrap_err(),
        DecodeError::WrongType("model")
    );
    assert_eq!(
        with("\"after\":0", "\"after\":-1"),
        DecodeError::TimeOutOfRange {
            field: "after",
            value: -1
        }
    );
    // Trailing text is ignored, as json-c does.
    assert!(decode(&format!("{good} x")).is_ok());
}

#[test]
fn a_model_for_another_host_is_refused() {
    let good = payload(&model_text(&Model::default()));
    let other = good.replace(GUID, "99999999-2222-3333-4444-555555555555");
    assert_eq!(
        decode(&other).unwrap_err(),
        DecodeError::OtherHost {
            target: "99999999-2222-3333-4444-555555555555".to_owned()
        }
    );
    // The host check comes before the model is read.
    let forged = other
        .replace("99999999-", "x\\nforged ")
        .replace("\"model\"", "\"modl\"");
    assert_eq!(
        decode(&forged).unwrap_err(),
        DecodeError::OtherHost {
            target: "(not log-safe)".to_owned()
        }
    );
    assert_eq!(loggable_guid("a".repeat(36).as_bytes()).len(), 36);
    assert_eq!(loggable_guid("a".repeat(37).as_bytes()), "(not log-safe)");
}

/// Inputs the C functions accept, checked against them with json-c 0.18.
#[test]
fn what_json_c_tolerates_is_accepted() {
    let good = payload(&model_text(&Model::default()));
    let extra = |member: &str| good.replacen('{', &format!("{{{member},"), 1);

    for text in [
        extra(r#""\ud800":0.1"#),
        extra("\"x\":\"a\tb\""),
        extra("/* c */ 'x':[NaN,-Infinity,007,1.,3.5e,]"),
        good.replace("\"chart\":\"c\"", r#""chart":"\ud800""#),
    ] {
        assert!(decode(&text).is_ok(), "{text}");
    }

    let mut raw = good.clone().into_bytes();
    let at = good.find("\"d\",").unwrap() + 1;
    raw.splice(at..at, *b"\t\xff");
    assert_eq!(decode_payload(&raw, GUID).unwrap().dimension, b"\t\xffd");

    let number = good.replace("\"min_dist\":0", "\"min_dist\":3.5e");
    assert_eq!(decode(&number).unwrap().min_dist, 3.5);
}

/// json-c keys are C strings, so this member replaces `version`.
#[test]
fn keys_end_at_a_nul() {
    let good = payload(&model_text(&Model::default()));
    let shadowed = format!(
        r#"{},"version\u0000q":123456789012345678901234567890}}"#,
        good.strip_suffix('}').unwrap()
    );
    assert_eq!(
        decode(&shadowed).unwrap_err(),
        DecodeError::WrongType("version")
    );
}

#[test]
fn hostile_nesting_does_not_crash() {
    let deep = "[".repeat(1_000_000);
    assert!(decode_payload(deep.as_bytes(), GUID).is_err());
    let nested = format!("{}{}", "[".repeat(1_000_000), "]".repeat(1_000_000));
    assert!(decode_payload(payload(&nested).as_bytes(), GUID).is_err());
    assert!(decode_payload(&[b'{', 0xff, b'}'], GUID).is_err());
}

#[test]
fn a_text_longer_than_any_model_is_not_parsed() {
    let guid = ids().machine_guid;
    let mut payload = format!("{{\"x\":[{}]}}", "0,".repeat(10_000)).into_bytes();
    let refused = |payload: &[u8]| decode_payload(payload, guid).unwrap_err().to_string();
    assert_eq!(
        refused(&payload),
        "the message of 20008 bytes is longer than any model"
    );
    payload = b"{}".to_vec();
    assert_eq!(refused(&payload), "missing key 'version'");
}
