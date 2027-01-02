// SPDX-License-Identifier: GPL-3.0-or-later
//! The scripts that tell people: their order, and what happens when they hang or cannot start.

use crate::messages::MOST_AT_ONCE as AT_ONCE;
use std::sync::{Arc, atomic::Ordering};

use nd_base::lock;
use nd_model::Chart;
use nd_process::scripts::STOPPED;
use netdata_health_engine::engine::Status;

use crate::{
    Child,
    messages::for_critical,
    tests::{
        daemon::{CHILD, Daemon, RAISED, chart, directory, fail, hang, short_lived, statuses},
        harness::Setup,
    },
};

pub(super) const FOR_CRITICAL: usize = for_critical(AT_ONCE);

#[test]
fn a_critical_message_does_not_wait_for_others_that_hang() {
    let directory = directory(RAISED);
    let mut daemon = Daemon::of(directory.path());
    let charts = daemon.charts(AT_ONCE);
    let (first, second) = charts.split_at(AT_ONCE - FOR_CRITICAL + 10);
    hang(&daemon, true);
    daemon.run_charts(3, &charts, 1);
    daemon.run_charts(1, first, 15);
    // the last places are not for warnings
    assert_eq!(daemon.started().len(), AT_ONCE - FOR_CRITICAL);
    daemon.run_charts(1, second, 25);
    let started = daemon.started();
    assert_eq!(started.len(), second.len());
    assert!(started.iter().all(|[_, status, _]| status == "CRITICAL"));
    // the time limit of the scripts is 30 seconds
    daemon.run(30, 1);
    assert_eq!(daemon.started().len(), 10);
    daemon.run(35, 1);
    let stopped = format!("SELECT COUNT(*) FROM health_log_detail WHERE exec_code = {STOPPED}");
    assert_eq!(daemon.count(&stopped), charts.len() as i64);
}

#[test]
fn messages_are_sent_by_urgency_and_those_of_an_alert_in_their_order() {
    let rules = RAISED.replace("to: ", "repeat: warning 5s\nto: ");
    let directory = directory(&rules);
    let mut daemon = Daemon::of(directory.path());
    let charts = daemon.charts(AT_ONCE - FOR_CRITICAL + 4);
    daemon.run_charts(3, &charts, 1);
    let (full, few) = charts.split_at(AT_ONCE - FOR_CRITICAL);
    // people know that these are raised
    daemon.run_charts(1, &few[..2], 15);
    assert_eq!(daemon.started().len(), 2);
    daemon.round();
    hang(&daemon, true);
    daemon.run_charts(1, full, 15);
    assert_eq!(daemon.started().len(), full.len());
    // all places but those for critical ones are taken: a repetition, a clear, a warning, and one that gets critical
    daemon.run_charts(7, &few[..1], 15);
    daemon.run_charts(1, &few[1..2], 1);
    daemon.run_charts(1, &few[2..], 15);
    assert_eq!(daemon.started(), [] as [[String; 3]; 0]);
    daemon.run_charts(1, &few[3..], 25);
    // it goes before the others, but not before its own warning
    let of = |chart: &Arc<Chart>, new: &str, old: &str| {
        [chart.id.to_string(), new.to_owned(), old.to_owned()]
    };
    assert_eq!(daemon.started(), [of(&few[3], "WARNING", "CLEAR")]);
    hang(&daemon, false);
    daemon.run(35, 1);
    let started = daemon.started();
    let place = |wanted: &[String; 3]| started.iter().position(|one| one == wanted);
    // behind its own warning, which was the last one to start
    assert!(place(&of(&few[3], "CRITICAL", "WARNING")).is_some());
    let places = [
        of(&few[2], "WARNING", "CLEAR"),
        of(&few[1], "CLEAR", "WARNING"),
        of(&few[0], "WARNING", "CLEAR"),
    ]
    .map(|wanted| place(&wanted).unwrap_or_else(|| panic!("{wanted:?} is not in {started:?}")));
    assert!(places.is_sorted(), "{places:?}");
}

#[test]
fn a_newer_message_replaces_a_repetition_that_waits() {
    let rules = RAISED.replace("to: ", "repeat: warning 5s\nto: ");
    let directory = directory(&rules);
    let mut daemon = Daemon::of(directory.path());
    let charts = daemon.charts(AT_ONCE - FOR_CRITICAL + 1);
    daemon.run_charts(3, &charts, 1);
    let (full, one) = charts.split_at(AT_ONCE - FOR_CRITICAL);
    daemon.run_charts(2, one, 15);
    hang(&daemon, true);
    daemon.run_charts(1, full, 15);
    daemon.started();
    daemon.run_charts(8, one, 15);
    daemon.run_charts(1, one, 1);
    hang(&daemon, false);
    daemon.run_charts(35, one, 1);
    let started = daemon.started();
    let of_one: Vec<_> = started
        .iter()
        .filter(|line| *line[0] == *one[0].id)
        .collect();
    assert_eq!(of_one.len(), 1, "{of_one:?}");
    assert_eq!(of_one[0][1], "CLEAR");
}

#[test]
fn a_script_that_does_not_start_is_tried_again() {
    let directory = directory(RAISED);
    let mut daemon = Daemon::of(directory.path());
    let fails = |daemon: &Daemon, fails| daemon.stage.scripts.fails.store(fails, Ordering::Relaxed);
    let sent = "SELECT COUNT(*) FROM health_log_detail WHERE flags & 4";
    daemon.run(3, 1);
    fails(&daemon, true);
    daemon.run(5, 15);
    assert_eq!(daemon.count(sent), 0);
    fails(&daemon, false);
    daemon.run(3, 15);
    assert_eq!(daemon.told().len(), 1);
    assert_eq!(daemon.count(sent), 1);
    // but not for ever
    fails(&daemon, true);
    daemon.run(70, 1);
    fails(&daemon, false);
    daemon.run(3, 1);
    assert_eq!(daemon.told(), []);
    assert_eq!(daemon.count(sent), 1);
}

/// It may have sent the message before it failed.
#[test]
fn a_script_that_has_failed_is_not_started_again() {
    let directory = directory(RAISED);
    let mut daemon = Daemon::of(directory.path());
    daemon.run(3, 1);
    daemon.stage.scripts.code.store(1, Ordering::Relaxed);
    daemon.run(20, 15);
    assert_eq!(daemon.told().len(), 1);
    let failed = "SELECT COUNT(*) FROM health_log_detail WHERE exec_code = 1";
    assert_eq!(daemon.count(failed), 1);
    let mut daemon = daemon.restart(directory.path(), true);
    daemon.run(5, 1);
    // people may have been told
    assert_eq!(daemon.told().len(), 1);
}

#[test]
fn a_script_that_is_not_supported_is_not_tried() {
    let own = format!(
        "{}exec: /own\n",
        RAISED.replace("template: ", "template: own_")
    );
    let directory = directory(&format!("{RAISED}\n\n{own}"));
    let mut daemon = Daemon::new(Setup {
        is_script_supported: false,
        ..Setup::new(directory.path())
    });
    daemon.run(3, 15);
    assert_eq!(daemon.status(), Some(Status::Warning));
    assert!(daemon.stage.health.is_silenced(b"", b"rule", b"", b""));
    daemon.stage.health.finish_messages();
    let lines = daemon.stage.scripts.take();
    let scripts: Vec<_> = lines.iter().map(|line| &*line[0]).collect();
    assert_eq!(scripts, ["/own"]);
    // both are in the history, and nothing waits or has failed
    let raised = "SELECT COUNT(*) FROM health_log_detail WHERE new_status = 3";
    assert_eq!(daemon.count(raised), 2);
    let tried = "SELECT COUNT(*) FROM health_log_detail WHERE exec_run_timestamp > 0";
    assert_eq!(daemon.count(tried), 1);
}

#[test]
fn a_message_that_does_not_start_holds_up_no_other() {
    let directory = directory(RAISED);
    let mut daemon = Daemon::of(directory.path());
    let charts = daemon.charts(40);
    daemon.run_charts(3, &charts, 1);
    let (bad, good) = charts.split_at(10);
    *lock(&daemon.stage.scripts.bad) = Some("CRITICAL");
    daemon.run_charts(1, bad, 25);
    daemon.run_charts(1, good, 15);
    assert_eq!(daemon.started().len(), good.len());
    daemon.run_charts(2, &good[..5], 1);
    assert_eq!(statuses(&daemon), ["CLEAR"; 5]);
    // a line that can be started later is
    *lock(&daemon.stage.scripts.bad) = None;
    daemon.run_charts(3, bad, 25);
    assert_eq!(statuses(&daemon), ["CRITICAL"; 10]);
}

/// In C its script would have started before the host was archived.
#[test]
fn a_message_that_waits_is_sent_although_its_host_is_archived() {
    let directory = directory(RAISED);
    let mut daemon = short_lived(directory.path());
    let health = daemon.stage.health.clone();
    let spec = crate::tests::harness::host_spec(CHILD, "child", 3600);
    let hosts = daemon.stage.hosts.clone();
    let child = hosts.define_host(&spec, health.clock()).unwrap();
    let connection = child.attach(health.clock()).unwrap();
    let on = Child {
        is_on: true,
        delay: 0,
        log_retention: 86_400,
    };
    health.child_connected(&child, &on);
    daemon.stage.chart(&child, &chart("test.child"));
    daemon.started();
    fail(&daemon, true);
    daemon.run_host(&child, 4);
    health.child_disconnected(&child, true);
    assert!(child.detach(connection, health.clock()));
    let host = Arc::clone(&child);
    drop(child);
    daemon.archive(&host);
    fail(&daemon, false);
    daemon.round();
    let [chart, status, _] = &daemon.started()[0];
    assert_eq!([&**chart, &**status], ["test.child", "WARNING"]);
    let sent = "SELECT COUNT(*) FROM health_log_detail WHERE new_status = 3 AND flags & 4";
    assert_eq!(daemon.count(sent), 2);
}

#[test]
fn an_alert_that_flaps_does_not_fill_the_queue() {
    let directory = directory(RAISED);
    let mut daemon = Daemon::of(directory.path());
    daemon.run(3, 1);
    fail(&daemon, true);
    for value in [25, 15, 1].repeat(7) {
        daemon.run(1, value);
        let (waiting, is_right) = daemon.stage.health.waiting_messages();
        assert!(is_right);
        assert!(waiting.iter().all(|count| *count <= 2), "{waiting:?}");
    }
    fail(&daemon, false);
    daemon.run(3, 1);
    assert_eq!(statuses(&daemon), ["CRITICAL", "CLEAR"]);
    // the others are decided
    let open = "SELECT COUNT(*) FROM health_log_detail WHERE NOT flags & 1";
    assert_eq!(daemon.count(open), 0);
}

#[test]
fn a_message_does_not_wait_for_ever_for_those_of_higher_urgency() {
    let directory = directory(RAISED);
    let mut daemon = Daemon::new(Setup {
        scripts_at_once: 8,
        ..Setup::new(directory.path())
    });
    let charts = daemon.charts(160);
    daemon.run_charts(3, &charts, 1);
    daemon.run(3, 1);
    hang(&daemon, true);
    daemon.run_charts(1, &charts[..8], 25);
    daemon.run(1, 15);
    daemon.run_charts(1, &charts[8..], 25);
    // eight of them each 30 seconds: ten minutes for all
    let mut waited = 0;
    while !statuses(&daemon).contains(&"WARNING".to_owned()) {
        daemon.run(1, 15);
        waited += 1;
        assert!(waited < 400);
    }
    assert!(waited > 280, "{waited}");
}
