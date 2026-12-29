// SPDX-License-Identifier: GPL-3.0-or-later
//! `KSfbar()` and `ks_2samp()` of C over many inputs. `tests/fixtures/c_ks.json` was made by a program built of
//! `KolmogorovSmirnovDist.c` and the two-sample function of `weights.c` (vkalintiris/sjr-health 5e09cda807): sizes
//! of 1 to 9000 with distances on both sides of every branch, and random samples with ties and unequal lengths.

use serde_json::Value;

use crate::{ks2::sorted_probability, ksdist};

fn close(a: f64, b: f64) -> bool {
    a == b || (a - b).abs() <= 1e-12 * a.abs().max(b.abs()).max(1e-300)
}

fn fixture() -> Value {
    serde_json::from_str(include_str!("../tests/fixtures/c_ks.json")).unwrap()
}

#[test]
fn distribution_as_c() {
    let fixture = fixture();
    let cases = fixture["complement"].as_array().unwrap();
    assert!(cases.len() > 400);
    let wrong: Vec<String> = cases
        .iter()
        .filter_map(|c| {
            let (n, x) = (c[0].as_u64().unwrap() as usize, c[1].as_f64().unwrap());
            let (theirs, ours) = (c[2].as_f64().unwrap(), ksdist::complement(n, x));
            (!close(theirs, ours)).then(|| format!("n {n} x {x}: C {theirs}, ours {ours}"))
        })
        .collect();
    assert!(wrong.is_empty(), "{} wrong: {wrong:#?}", wrong.len());
}

#[test]
fn two_samples_as_c() {
    let fixture = fixture();
    for case in fixture["two_samples"].as_array().unwrap() {
        let numbers = |key: &str| {
            let mut v: Vec<i64> = case[key]
                .as_array()
                .unwrap()
                .iter()
                .map(|v| v.as_i64().unwrap())
                .collect();
            v.sort_unstable();
            v
        };
        let shifts = case["shifts"].as_u64().unwrap() as u32;
        let ours = sorted_probability(&numbers("baseline"), &numbers("highlight"), shifts);
        match case["probability"].as_f64() {
            Some(c) => assert!(
                ours.is_some_and(|o| close(c.clamp(0.0, 1.0), o)),
                "C {c}, ours {ours:?}: {case}"
            ),
            None => assert_eq!(ours, None, "{case}"),
        }
    }
}
