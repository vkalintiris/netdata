// SPDX-License-Identifier: GPL-3.0-or-later
//! Collectors that wait for the daemon's decision before they start a job (restore-v1).

use tempfile::TempDir;

use crate::support::*;

#[tokio::test]
async fn a_waiting_job_gets_its_decision() {
    let dir = TempDir::new().unwrap();
    let registration = format!("{SINGLE} restore-v1 g1 request");
    let daemon = start(&dir);
    let plugin = Plugin::new();
    plugin.answer(|_| Some(202));
    assert!(daemon.line(&plugin, &registration));
    let first = plugin.calls();
    assert!(
        matches!(first.as_slice(), [c] if c.starts_with("config test:single restore g1 ") && c.ends_with(" enabled file")),
        "{first:?}"
    );

    assert_eq!(
        daemon
            .admin("update", "test:single", "", r#"{"a":1}"#)
            .await,
        202
    );
    let update = plugin.calls();
    assert!(
        matches!(update.as_slice(), [c] if c.starts_with("config test:single update restore-v1 g1 ")),
        "{update:?}"
    );
    drop(daemon);

    // after a restart the saved payload goes with the decision, and a rejected one blocks the job
    let daemon = start(&dir);
    let plugin = Plugin::new();
    plugin.answer(|_| Some(422));
    assert!(daemon.line(&plugin, &registration));
    let calls = plugin.calls.lock().unwrap().clone();
    assert!(
        matches!(calls.as_slice(), [(c, p)] if c.ends_with(" enabled saved") && p == r#"{"a":1}"#),
        "{calls:?}"
    );
    assert_eq!(daemon.node("test:single").await["status"], "failed");
    assert_eq!(daemon.admin("enable", "test:single", "", "").await, 503);
}

#[tokio::test]
async fn an_unanswered_decision_keeps_the_job_pending() {
    let dir = TempDir::new().unwrap();
    let daemon = start(&dir);
    let plugin = Plugin::new();
    plugin.answer(|_| None);
    assert!(daemon.line(&plugin, &format!("{SINGLE} restore-v1 g1 request")));
    assert_eq!(daemon.admin("restart", "test:single", "", "").await, 503);
}
