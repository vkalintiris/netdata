// SPDX-License-Identifier: GPL-3.0-or-later
//! When an end is reported, and what the report holds.

use std::fs;

use nd_status_file::*;
use serde_json::Value;

use crate::support::{NOW, locations, saved, start};

const RUNNING: &[u8] = include_bytes!("../fixtures/c-running.json");

#[test]
fn an_event_is_posted_once_a_day() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let locations = locations(root);
    fs::write(locations.primary.join(STATUS_FILENAME), RUNNING).unwrap();
    let mut session = start(root);
    let last = session.check_last_exit();
    assert!(last.log.contains("Last exit status:") && last.log.contains("\"restarts\""));
    let report = |s: &mut Session, now| s.report(&last, ReportMode::All, false, 1, now);

    let first = report(&mut session, NOW).unwrap();
    // not delivered, so not marked
    assert!(report(&mut session, NOW).is_some());
    session.posted(&first, NOW);
    assert_eq!(saved(root).agent.posts, 1);
    assert!(report(&mut session, NOW + 22 * 3_600_000_000).is_none());
    assert!(report(&mut session, NOW + 24 * 3_600_000_000).is_some());
    // the clock went back: the time of the post is in the future
    assert!(report(&mut session, NOW - 3_600_000_000).is_some());

    // a test machine does not report its first run; off reports nothing
    assert!(
        session
            .report(&last, ReportMode::Off, false, 1, NOW)
            .is_none()
    );
    assert!(
        session
            .report(&last, ReportMode::All, true, 1, NOW)
            .is_none()
    );
}

#[test]
fn a_new_install_reports_this_run() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let mut session = start(root);
    let last = session.check_last_exit();
    // while the status cannot be saved, the report could repeat for ever
    for location in ["lib", "cache"] {
        fs::create_dir(root.join(location).join(STATUS_FILENAME)).unwrap();
    }
    assert!(
        session
            .report(&last, ReportMode::All, false, 1, NOW)
            .is_none()
    );
    for location in ["lib", "cache"] {
        fs::remove_dir(root.join(location).join(STATUS_FILENAME)).unwrap();
    }

    let report = session
        .report(&last, ReportMode::All, false, 1, NOW)
        .unwrap();
    let body: Value = serde_json::from_slice(&report.body).unwrap();
    assert_eq!(body["agent"]["status"], "none");
    assert_eq!(body["agent"]["version"], "v2");
}

#[test]
fn reports_are_on_where_the_user_or_a_claimed_agent_wants_them() {
    assert_eq!(ReportMode::parse("", true), ReportMode::All);
    assert_eq!(ReportMode::parse("", false), ReportMode::Off);
    assert_eq!(ReportMode::parse("crashes", false), ReportMode::Crashes);
    assert_eq!(ReportMode::parse("no", true), ReportMode::Off);
    let mut connected = Status::default();
    assert!(!default_reports_enabled(
        false,
        &connected,
        &Status::default()
    ));
    connected.agent.claim_id = Id([1; 16]);
    assert!(default_reports_enabled(
        false,
        &Status::default(),
        &connected
    ));
}
