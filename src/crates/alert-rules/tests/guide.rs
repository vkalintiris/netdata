// SPDX-License-Identifier: GPL-3.0-or-later
//! The examples of the guide for users, `src/health/alert-rules.md`, are correct.
use netdata_alert_rules::{
    file::{self, File},
    settings::Overrides,
};

const GUIDE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../health/alert-rules.md");

fn guide() -> String {
    std::fs::read_to_string(GUIDE).expect("the guide is there")
}

/// Without the spaces that all lines have, as in an item of a list.
fn dedent(text: &str) -> String {
    let lines = || text.lines().filter(|line| !line.trim().is_empty());
    let spaces = |line: &str| line.len() - line.trim_start().len();
    let shared = lines().map(spaces).min().unwrap_or(0);
    text.lines()
        .map(|line| line.get(shared..).unwrap_or(""))
        .collect::<Vec<_>>()
        .join("\n")
}

/// A file with one rule, which is an item of a list.
fn rule(item: &str) -> String {
    let item = item.replace('\n', "\n      ");
    format!("groups:\n  - name: g\n    rules:\n      {item}\n")
}

fn rule_of(fields: &str) -> String {
    rule(&format!("- {}", fields.replace('\n', "\n  ")))
}

fn parse(text: &str) -> Result<File, String> {
    file::parse(text, Default::default()).map_err(|problems| format!("{problems:?}\n{text}"))
}

#[test]
fn the_examples_are_rules() {
    let guide = guide();
    let blocks = guide.split("```yaml\n").skip(1);
    let blocks: Vec<_> = blocks
        .map(|rest| dedent(rest.split("```").next().expect("the block ends")))
        .collect();
    assert!(blocks.len() >= 6);
    let (mut rules, mut overrides) = (Vec::new(), Vec::new());
    for block in &blocks {
        let text = match block.split(':').next() {
            Some("groups" | "overrides") => block.clone(),
            Some("- alert") => rule(block),
            _ => rule_of(&format!("alert: a\nexpr: x\n{block}")),
        };
        let file = parse(&text).unwrap_or_else(|problems| panic!("{problems}"));
        rules.extend(file.groups.into_iter().flat_map(|group| group.rules));
        overrides.extend(file.overrides);
    }
    let overrides = Overrides {
        files: overrides,
        dashboard: Vec::new(),
    };
    assert!(!overrides.files.is_empty());
    assert_eq!(overrides.problems(rules.iter()), Vec::<String>::new());
}

#[test]
fn what_it_says_not_to_write_is_refused() {
    let guide = guide();
    let mut rows = 0;
    for line in guide.lines().filter(|line| line.starts_with("| `expr: ")) {
        let cells: Vec<_> = line.split('|').map(str::trim).collect();
        let fields = |cell: &str| {
            let codes = cell.split('`').skip(1).step_by(2);
            let fields: Vec<_> = ["alert: a"].into_iter().chain(codes).collect();
            fields.join("\n")
        };
        let has_levels = |cell: &str| match cell.contains("warning:") {
            true => fields(cell),
            false => fields(cell) + "\nwarning: {above: 1}",
        };
        assert!(parse(&rule_of(&has_levels(cells[1]))).is_err(), "{line}");
        parse(&rule_of(&has_levels(cells[2]))).unwrap_or_else(|problems| panic!("{problems}"));
        rows += 1;
    }
    assert_eq!(rows, 3);
}
