// SPDX-License-Identifier: GPL-3.0-or-later
//! `patterns.jsonl` has patterns, names, and whether `simple_pattern.c` accepts the name (`netdata -W simple-pattern`).
//! Without patterns that have no word, like `!`: C makes nothing of them, and all its callers take that as no condition.
use netdata_health_engine::pattern::Pattern;

#[test]
fn the_answers_of_c() {
    let cases = include_str!("patterns.jsonl").lines();
    let mut count = 0;
    for case in cases {
        let (pattern, name, is_accepted): (String, String, bool) =
            serde_json::from_str(case).expect("a case");
        let answer = Pattern::new(pattern.as_bytes()).accepts(name.as_bytes());
        assert_eq!(answer, is_accepted, "{pattern:?} on {name:?}");
        count += 1;
    }
    assert!(count > 1000);
}
