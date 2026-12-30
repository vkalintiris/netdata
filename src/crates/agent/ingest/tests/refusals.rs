// SPDX-License-Identifier: GPL-3.0-or-later
//! Samples that do not go into their chart are counted and told; long texts of a peer stay whole.

#![allow(clippy::unwrap_used)]

mod support;

use std::fmt::Write as _;
use std::sync::{Arc, Mutex};

use nd_ingest::{Refused, Session};
use nd_model::ChartFlags;
use support::{Daemon, Noted};
use tracing::field::{Field, Visit};
use tracing::span::{Attributes, Id, Record};
use tracing::{Event, Level, Metadata, Subscriber};

const NOW: i64 = 1_700_000_000;

/// The warnings of this thread, one line each.
#[derive(Clone, Default)]
struct Log(Arc<Mutex<Vec<String>>>);

struct Line(String);
impl Visit for Line {
    fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
        write!(self.0, " {}={value:?}", field.name()).unwrap();
    }
}

impl Subscriber for Log {
    fn enabled(&self, metadata: &Metadata<'_>) -> bool {
        *metadata.level() <= Level::WARN
    }
    fn new_span(&self, _: &Attributes<'_>) -> Id {
        Id::from_u64(1)
    }
    fn record(&self, _: &Id, _: &Record<'_>) {}
    fn record_follows_from(&self, _: &Id, _: &Id) {}
    fn event(&self, event: &Event<'_>) {
        let mut line = Line(String::new());
        event.record(&mut line);
        self.0.lock().unwrap().push(line.0);
    }
    fn enter(&self, _: &Id) {}
    fn exit(&self, _: &Id) {}
}

impl Log {
    fn take(&self) -> Vec<String> {
        std::mem::take(&mut self.0.lock().unwrap())
    }
}

fn watched(test: impl FnOnce(&Log)) {
    let log = Log::default();
    tracing::subscriber::with_default(log.clone(), || test(&log));
}

fn feed(session: &mut Session<Noted>, lines: &str) {
    for line in lines.split_inclusive('\n') {
        session.feed(line.as_bytes(), &mut Vec::new()).unwrap();
    }
}

const DEFINE: &str = "CHART t.c '' T u f ctx line 1 1\nDIMENSION a\nDIMENSION b\n";
const BAD_POINT: &str = "BEGIN2 t.c 1 0 #\nSET2 a 1 # A\nSET2 b 2 # A\nEND2\n";

#[test]
fn the_first_refusal_is_told_and_then_a_sum_each_minute() {
    watched(|log| {
        let daemon = Daemon::new();
        let mut session = daemon.child(daemon.child_host(), false);
        feed(&mut session, DEFINE);
        let good = format!("BEGIN2 t.c 1 {NOW} #\nSET2 a 1 # A\nEND2\n");
        feed(&mut session, &good);
        assert_eq!(session.refused(), Refused::default());
        assert_eq!(log.take(), Vec::<String>::new());

        feed(&mut session, BAD_POINT);
        let lines = log.take();
        assert_eq!(lines.len(), 1, "{lines:?}");
        for part in ["host=child", "chart=t.c", "not valid", "samples=2"] {
            assert!(lines[0].contains(part), "{part} in {}", lines[0]);
        }

        daemon.set_time((NOW as u64 + 59) * 1_000_000);
        feed(&mut session, BAD_POINT);
        assert_eq!(log.take(), Vec::<String>::new());

        daemon.set_time((NOW as u64 + 61) * 1_000_000);
        feed(&mut session, BAD_POINT);
        let lines = log.take();
        assert_eq!(lines.len(), 1, "{lines:?}");
        assert!(
            lines[0].contains("samples=4 invalid_time=4"),
            "{}",
            lines[0]
        );
        assert_eq!(session.refused().invalid_time, 6);

        // what a minute did not see is told at the end
        feed(&mut session, BAD_POINT);
        assert_eq!(log.take(), Vec::<String>::new());
        session.close();
        let lines = log.take();
        assert!(lines[0].contains("samples=2"), "{lines:?}");
    });
}

/// Good samples of another chart let the sum out, when nothing more is refused.
#[test]
fn a_sum_does_not_wait_for_the_next_refusal() {
    watched(|log| {
        let daemon = Daemon::new();
        let mut session = daemon.child(daemon.child_host(), false);
        feed(&mut session, DEFINE);
        feed(&mut session, BAD_POINT);
        feed(&mut session, BAD_POINT);
        log.take();
        let later = NOW + 70;
        daemon.set_time(later as u64 * 1_000_000);
        feed(
            &mut session,
            &format!("BEGIN2 t.c 1 {later} #\nSET2 a 1 # A\nEND2\n"),
        );
        let lines = log.take();
        assert!(lines[0].contains("samples=2"), "{lines:?}");
    });
}

#[test]
fn a_chart_whose_collection_ended_refuses() {
    watched(|log| {
        let daemon = Daemon::new();
        let mut session = daemon.plugin();
        feed(&mut session, DEFINE);
        let chart = daemon.localhost.chart_by_id("t.c").unwrap();
        chart.set_flags(ChartFlags::COLLECTION_FINISHED);
        feed(&mut session, "BEGIN t.c\nSET a = 1\nEND\n");
        assert_eq!(session.refused().collection_ended, 1);
        let lines = log.take();
        assert!(lines[0].contains("plugin=\"test.plugin\""), "{lines:?}");
    });
}

#[test]
fn a_dimension_that_is_gone_refuses() {
    watched(|_| {
        let daemon = Daemon::new();
        let mut session = daemon.plugin();
        feed(&mut session, DEFINE);
        feed(&mut session, "BEGIN t.c\nSET a = 1\nSET b = 1\n");
        let chart = daemon.localhost.chart_by_id("t.c").unwrap();
        chart.set_dimension_obsolete(&chart.dimension("a").unwrap());
        // long after, the cleanup removes it
        assert_eq!(daemon.hosts.clean_up(4_000_000_000).dimensions, 1);
        feed(&mut session, "END\n");
        assert_eq!(session.refused().dimension_gone, 1);
        assert_eq!(session.refused().total(), 1);
    });
}

#[test]
fn a_clock_that_stepped_back_refuses() {
    watched(|_| {
        let daemon = Daemon::new();
        let mut session = daemon.plugin();
        feed(&mut session, DEFINE);
        feed(&mut session, "BEGIN t.c\nSET a = 1\nEND\n");
        // no more than a minute: beyond that the chart starts again at the clock
        daemon.set_time((NOW as u64 - 50) * 1_000_000);
        feed(&mut session, "BEGIN t.c\nSET a = 1\nEND\n");
        assert_eq!(session.refused().clock_back, 1);
    });
}

#[test]
fn history_without_usable_times_refuses() {
    watched(|_| {
        let daemon = Daemon::new();
        let mut session = daemon.child(daemon.child_host(), false);
        feed(&mut session, DEFINE);
        // a window of the future
        let lines = format!(
            "RBEGIN t.c {} {} {NOW}\nRSET a 1 A\nRSET b 1 A\nREND 1 1 1 true 1 1 {NOW}\n",
            NOW + 100,
            NOW + 101
        );
        feed(&mut session, &lines);
        assert_eq!(session.refused().invalid_time, 2);
    });
}

#[test]
fn long_texts_of_a_peer_stay_whole() {
    let daemon = Daemon::new();
    let mut session = daemon.plugin();
    let long = "é".repeat(3000);
    let lines = format!("CHART t.c '' {long} u f c line 1 1\nDIMENSION {long} {long}\n");
    feed(&mut session, &lines);
    let chart = daemon.localhost.chart_by_id("t.c").unwrap();
    assert_eq!(*chart.info().title, *long);
    let dimension = chart.dimension(&long).unwrap();
    assert_eq!(*dimension.info().name, *long);
}
