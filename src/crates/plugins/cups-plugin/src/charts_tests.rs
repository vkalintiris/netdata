// SPDX-License-Identifier: GPL-3.0-or-later

use std::collections::BTreeMap;
use std::sync::Arc;

use nd_plugin::{ChartType, MemoryOptions, ModuleDef, Recorder, Setup, Sink, Start, Tick};
use nd_plugin_test::TestDaemon;

use super::*;
use crate::model::{Job, Printer};

fn snapshot(queues: &[&str], jobs: &[(&str, i32, i32)]) -> Snapshot {
    let printers: Vec<_> = queues
        .iter()
        .map(|name| Printer {
            name: name.to_string(),
            accepting_jobs: true,
            shared: false,
            state: Some(3),
        })
        .collect();
    let jobs: Vec<_> = jobs
        .iter()
        .map(|&(destination, state, kilobytes)| Job {
            destination: destination.to_string(),
            state,
            kilobytes,
        })
        .collect();
    Snapshot::new(&printers, Some(&jobs))
}

struct Shown {
    charts: Charts,
    recorder: Arc<Recorder>,
    /// The recorder, unless the test wants another one.
    sink: Arc<dyn Sink>,
}

impl Shown {
    fn new() -> Self {
        let module: ModuleDef = ModuleDef {
            module: "",
            ..ModuleDef::new(
                "cups.plugin",
                "cups",
                Start::Module(|_| Err(nd::Failure::disable("unused"))),
            )
        };
        let setup = Setup::bare(MemoryOptions::new([]), "".into(), 1);
        let recorder = Recorder::new();
        Self {
            charts: Charts::new(&setup.env(&module)),
            sink: recorder.clone(),
            recorder,
        }
    }

    fn update(&mut self, snapshot: &Snapshot) {
        let cx = Cx {
            sink: &*self.sink,
            tick: Tick::read(1),
        };
        self.charts.update(&cx, snapshot);
        self.sink.end_of_tick();
    }

    fn priorities(&self) -> BTreeMap<String, (i32, bool)> {
        let charts = self.recorder.charts();
        charts
            .iter()
            .map(|(id, chart)| (id.clone(), (chart.priority, chart.obsolete)))
            .collect()
    }
}

#[test]
fn charts_of_the_server_and_of_a_destination() {
    let mut shown = Shown::new();
    shown.update(&snapshot(&["laser"], &[("laser", 3, 12), ("laser", 5, 7)]));
    let charts = shown.recorder.charts();

    let described: Vec<_> = charts
        .iter()
        .map(|(id, c)| {
            let dimensions: Vec<_> = c.dimensions.iter().map(|d| d.id.as_str()).collect();
            format!(
                "{id} {} {} {} {:?} {} {} {}",
                c.context,
                c.family,
                c.units,
                c.kind,
                c.title,
                c.plugin,
                dimensions.join(",")
            )
        })
        .collect();
    let jobs = "pending,held,processing";
    assert_eq!(
        described,
        [
            format!("cups.job_num_laser cups.destination_job_num laser jobs Stacked Active jobs of laser cups.plugin {jobs}"),
            format!("cups.job_size_laser cups.destination_job_size laser KB Stacked Active jobs size of laser cups.plugin {jobs}"),
            "cups.dest_state cups.dests_state overview dests Stacked Destinations by state cups.plugin idle,printing,stopped".to_string(),
            "cups.dest_option cups.dests_option overview dests Line Destinations by option cups.plugin total,acceptingjobs,shared".to_string(),
            format!("cups.job_num cups.job_num overview jobs Stacked Active jobs cups.plugin {jobs}"),
            format!("cups.job_size cups.job_size overview KB Stacked Active jobs size cups.plugin {jobs}"),
        ]
    );
    assert!(charts.values().all(|c| c.module.is_empty()));
    assert!(charts.values().all(|c| c.kind != ChartType::Area));

    let value = |id: &str, dimension| charts.get(id).and_then(|c| c.value(dimension));
    assert_eq!(value("cups.job_size_laser", "pending"), Some(12));
    assert_eq!(value("cups.job_size", "processing"), Some(7));
    assert_eq!(value("cups.dest_option", "total"), Some(1));
    assert_eq!(value("cups.dest_state", "idle"), Some(1));
}

#[test]
fn a_destination_that_goes_ends_its_charts_and_counts_anew_when_it_returns() {
    let mut shown = Shown::new();
    shown.update(&snapshot(&["a", "b"], &[]));
    let of = |shown: &Shown, id: &str| shown.priorities().get(id).copied();
    assert_eq!(of(&shown, "cups.job_num_a"), Some((100005, false)));
    assert_eq!(of(&shown, "cups.job_size_a"), Some((100006, false)));
    assert_eq!(of(&shown, "cups.job_num_b"), Some((100006, false)));
    assert_eq!(of(&shown, "cups.job_size"), Some((100003, false)));

    // a job keeps a destination that is no queue any more
    shown.update(&snapshot(&["b"], &[("a", 4, 1)]));
    assert_eq!(of(&shown, "cups.job_num_a"), Some((100005, false)));

    shown.update(&snapshot(&["b"], &[]));
    assert_eq!(of(&shown, "cups.job_num_a"), Some((100005, true)));
    assert_eq!(of(&shown, "cups.job_size_a"), Some((100006, true)));

    shown.update(&snapshot(&["a", "b"], &[]));
    assert_eq!(of(&shown, "cups.job_num_a"), Some((100007, false)));
}

/// What the daemon refuses would disable the plugin.
#[test]
fn the_daemon_takes_it() {
    let daemon = TestDaemon::new();
    let mut shown = Shown::new();
    shown.sink = nd_plugin::PluginSink::to(daemon.clone());
    let jobs = [("laser \"2\"", 3, 12)];
    shown.update(&snapshot(&["laser \"2\""], &jobs));
    shown.update(&snapshot(&["laser \"2\""], &jobs));
    shown.update(&snapshot(&[], &[]));
    assert_eq!(daemon.charts().len(), 6, "{:?}", daemon.charts());
}
