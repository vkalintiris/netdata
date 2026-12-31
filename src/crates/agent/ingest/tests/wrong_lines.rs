// SPDX-License-Identifier: GPL-3.0-or-later
//! Which lines end a plugin and which are skipped, as the C daemon did.

#![allow(clippy::unwrap_used)]

mod support;

use support::Daemon;

#[test]
fn the_same_lines_end_a_plugin_as_in_c() {
    judge(include_str!("fixtures/plugin-lines.txt"), 81);
}

/// Only what the parser refuses: what a configuration layer refuses is for `Outward::config`.
#[test]
fn the_same_config_lines_end_a_plugin_as_in_c() {
    judge(include_str!("fixtures/config-lines.txt"), 32);
}

fn judge(fixture: &str, count: usize) {
    let mut differences = Vec::new();
    let mut cases = 0;
    for block in fixture.split("== ").skip(1) {
        let (head, lines) = block.split_once('\n').unwrap();
        let (verdict, number) = head.split_once(' ').unwrap();
        cases += 1;
        let daemon = Daemon::new();
        let mut session = daemon.plugin();
        let mut reply = Vec::new();
        let prelude = format!("CHART t.c{number} '' 'T' 'u' f ctx line 1 1\nDIMENSION a\n");
        let stopped = prelude.lines().chain(lines.lines()).find_map(|line| {
            let line = format!("{line}\n");
            session
                .feed(line.as_bytes(), &mut reply)
                .err()
                .map(|stop| (line, stop))
        });
        session.close();
        if stopped.is_some() != (verdict == "reject") {
            differences.push(format!(
                "case {number} (C: {verdict}): {lines:?} -> {stopped:?}"
            ));
        }
    }
    assert_eq!(cases, count);
    assert!(differences.is_empty(), "{}", differences.join("\n"));
}
