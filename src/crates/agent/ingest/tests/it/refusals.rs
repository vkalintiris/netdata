// SPDX-License-Identifier: GPL-3.0-or-later
//! Samples that do not go into their chart are counted and told.

use nd_ingest::Refused;
use nd_model::ChartFlags;
use nd_test::Log;

use crate::daemon::{Daemon, NOW, send};

/// What was warned of since the last time.
fn warnings(log: &Log) -> Vec<String> {
    let mut lines = log.take();
    lines.retain(|line| line.starts_with("WARN") || line.starts_with("ERROR"));
    lines
}

const DEFINE: &str = "CHART t.c '' T u f ctx line 1 1\nDIMENSION a\nDIMENSION b\n";
const BAD_POINT: &str = "BEGIN2 t.c 1 0 #\nSET2 a 1 # A\nSET2 b 2 # A\nEND2\n";

#[test]
fn the_first_refusal_is_told_and_then_a_sum_each_minute() {
    Log::of_this_thread(|log| {
        let daemon = Daemon::new();
        let mut session = daemon.child(daemon.child_host(), false);
        send(&mut session, DEFINE);
        let good = format!("BEGIN2 t.c 1 {NOW} #\nSET2 a 1 # A\nEND2\n");
        send(&mut session, &good);
        assert_eq!(session.refused(), Refused::default());
        assert_eq!(warnings(log), Vec::<String>::new());

        send(&mut session, BAD_POINT);
        let lines = warnings(log);
        assert_eq!(lines.len(), 1, "{lines:?}");
        for part in ["host=child", "chart=t.c", "not valid", "samples=2"] {
            assert!(lines[0].contains(part), "{part} in {}", lines[0]);
        }

        daemon.set_time((NOW as u64 + 59) * 1_000_000);
        send(&mut session, BAD_POINT);
        assert_eq!(warnings(log), Vec::<String>::new());

        daemon.set_time((NOW as u64 + 61) * 1_000_000);
        send(&mut session, BAD_POINT);
        let lines = warnings(log);
        assert_eq!(lines.len(), 1, "{lines:?}");
        assert!(
            lines[0].contains("samples=4 invalid_time=4"),
            "{}",
            lines[0]
        );
        assert_eq!(session.refused().invalid_time, 6);

        // what a minute did not see is told at the end
        send(&mut session, BAD_POINT);
        assert_eq!(warnings(log), Vec::<String>::new());
        session.close();
        let lines = warnings(log);
        assert!(lines[0].contains("samples=2"), "{lines:?}");
    });
}

/// Good samples of another chart let the sum out, when nothing more is refused.
#[test]
fn a_sum_does_not_wait_for_the_next_refusal() {
    Log::of_this_thread(|log| {
        let daemon = Daemon::new();
        let mut session = daemon.child(daemon.child_host(), false);
        send(&mut session, DEFINE);
        send(&mut session, BAD_POINT);
        send(&mut session, BAD_POINT);
        warnings(log);
        let later = NOW + 70;
        daemon.set_time(later as u64 * 1_000_000);
        send(
            &mut session,
            &format!("BEGIN2 t.c 1 {later} #\nSET2 a 1 # A\nEND2\n"),
        );
        let lines = warnings(log);
        assert!(lines[0].contains("samples=2"), "{lines:?}");
    });
}

#[test]
fn a_chart_whose_collection_ended_refuses() {
    Log::of_this_thread(|log| {
        let daemon = Daemon::new();
        let mut session = daemon.plugin();
        send(&mut session, DEFINE);
        let chart = daemon.localhost.chart_by_id("t.c").unwrap();
        chart.set_flags(ChartFlags::COLLECTION_FINISHED);
        send(&mut session, "BEGIN t.c\nSET a = 1\nEND\n");
        assert_eq!(session.refused().collection_ended, 1);
        let lines = warnings(log);
        assert!(lines[0].contains("plugin=\"test.plugin\""), "{lines:?}");
    });
}

#[test]
fn a_dimension_that_is_gone_refuses() {
    let daemon = Daemon::new();
    let mut session = daemon.plugin();
    send(&mut session, DEFINE);
    send(&mut session, "BEGIN t.c\nSET a = 1\nSET b = 1\n");
    let chart = daemon.localhost.chart_by_id("t.c").unwrap();
    chart.set_dimension_obsolete(&chart.dimension("a").unwrap());
    // long after, the cleanup removes it
    assert_eq!(daemon.hosts.clean_up(4_000_000_000).dimensions, 1);
    send(&mut session, "END\n");
    assert_eq!(session.refused().dimension_gone, 1);
    assert_eq!(session.refused().total(), 1);
}

#[test]
fn a_clock_that_stepped_back_refuses() {
    let daemon = Daemon::new();
    let mut session = daemon.plugin();
    send(&mut session, DEFINE);
    send(&mut session, "BEGIN t.c\nSET a = 1\nEND\n");
    // no more than a minute: beyond that the chart starts again at the clock
    daemon.set_time((NOW as u64 - 50) * 1_000_000);
    send(&mut session, "BEGIN t.c\nSET a = 1\nEND\n");
    assert_eq!(session.refused().clock_back, 1);
}

#[test]
fn history_without_usable_times_refuses() {
    let daemon = Daemon::new();
    let mut session = daemon.child(daemon.child_host(), false);
    send(&mut session, DEFINE);
    // a window of the future
    let lines = format!(
        "RBEGIN t.c {} {} {NOW}\nRSET a 1 A\nRSET b 1 A\nREND 1 1 1 true 1 1 {NOW}\n",
        NOW + 100,
        NOW + 101
    );
    send(&mut session, &lines);
    assert_eq!(session.refused().invalid_time, 2);
}
