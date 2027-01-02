// SPDX-License-Identifier: GPL-3.0-or-later
//! Labels of charts, and what their commit removes.

use crate::daemon::{Daemon, feed};

#[test]
fn a_label_without_commit_shows() {
    let daemon = Daemon::new();
    let mut session = daemon.plugin();
    let lines = "CHART t.c '' T u f ctx line 1 1\nCLABEL first 1 1\nCLABEL_COMMIT\nCHART t.c\nCLABEL second 2 1\n";
    feed(&mut session, lines).unwrap();
    let chart = daemon.localhost.chart_by_id("t.c").unwrap();
    let has = |name: &str| chart.labels().get(name).map(|v| v.to_string());
    assert_eq!(has("second"), Some("2".into()));
    assert_eq!(has("first"), Some("1".into()), "only a commit removes");
    feed(&mut session, "CLABEL_COMMIT\n").unwrap();
    assert_eq!(has("first"), None);
}

#[test]
fn a_commit_of_labels_without_usable_names_removes_the_others() {
    let daemon = Daemon::new();
    let mut session = daemon.plugin();
    let lines = "CHART t.c '' T u f ctx line 1 1\nCLABEL first 1 1\nCLABEL_COMMIT\nCLABEL _ 2 1\nCLABEL_COMMIT\n";
    feed(&mut session, lines).unwrap();
    let chart = daemon
        .hosts
        .localhost()
        .unwrap()
        .chart_by_id("t.c")
        .unwrap();
    assert!(chart.labels().get("first").is_none());
}
