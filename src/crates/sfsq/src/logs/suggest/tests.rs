use super::*;

#[test]
fn levels_are_the_fixed_list_filtered_without_case() {
    let cases: [(&str, Vec<&str>); 5] = [
        (
            "",
            vec![
                "trace", "debug", "info", "warn", "error", "fatal", "unknown",
            ],
        ),
        ("R", vec!["trace", "warn", "error"]),
        ("a", vec!["trace", "warn", "fatal"]),
        ("UNK", vec!["unknown"]),
        ("é", vec![]),
    ];
    for (term, expected) in cases {
        assert_eq!(suggest_levels(term), expected, "{term:?}");
    }
}
