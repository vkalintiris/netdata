// SPDX-License-Identifier: GPL-3.0-or-later
use std::{cell::RefCell, path::PathBuf, rc::Rc, sync::Arc};

use nd_plugin::{Algorithm, ChartType, MemoryOptions, Recorded, Recorder, Setup, Sink, Tick};
use nd_plugin_test::TestDaemon;
use netlink::testing::{attribute, done, error, record};

use super::*;
use crate::conntrack::{CONNECTIONS, EXPECTATIONS};
use crate::kernel::Query;
use crate::kernel::testing::{RECORDED_SEQ, Replay};
use crate::nfacct::OBJECTS;

/// What the kernel answers; the test changes it between ticks.
#[derive(Clone)]
struct Scripted(Rc<RefCell<Replay>>);

impl Kernel for Scripted {
    fn records(
        &mut self,
        query: Query,
        record: &mut netlink::Record,
    ) -> Result<(), netlink::Error> {
        self.0.borrow_mut().records(query, record)
    }
}

impl Scripted {
    fn set(&self, query: Query, datagrams: Vec<Vec<u8>>) {
        let answers = &mut self.0.borrow_mut().0;
        answers.retain(|(known, _)| *known != query);
        answers.push((query, datagrams));
    }

    /// Records with these attributes, each after its `nfgenmsg`.
    fn answer(&self, query: Query, records: &[Vec<u8>]) {
        let kind = u16::from(query.subsystem) << 8;
        let mut datagrams: Vec<_> = records
            .iter()
            .map(|attributes| record(kind, RECORDED_SEQ, &[&[0; 4][..], attributes].concat()))
            .collect();
        datagrams.push(done(RECORDED_SEQ, 0));
        self.set(query, datagrams);
    }

    fn refuse(&self, query: Query) {
        // EPERM
        self.set(query, vec![error(RECORDED_SEQ, -1)]);
    }
}

fn object(name: &str, packets: u64, bytes: u64) -> Vec<u8> {
    [
        attribute(1, format!("{name}\0").as_bytes()),
        attribute(2, &packets.to_be_bytes()),
        attribute(3, &bytes.to_be_bytes()),
    ]
    .concat()
}

/// One processor: each attribute type has its own number as its value.
fn counters(types: u16) -> Vec<u8> {
    (1..=types)
        .flat_map(|kind| attribute(kind, &u32::from(kind).to_be_bytes()))
        .collect()
}

struct Bench {
    kernel: Scripted,
    module: Netfilter,
    recorder: Arc<Recorder>,
    /// The recorder, unless the test wants another one.
    sink: Arc<dyn Sink>,
}

impl Bench {
    fn new() -> Self {
        let kernel = Scripted(Rc::new(RefCell::new(Replay(Vec::new()))));
        kernel.answer(OBJECTS, &[]);
        kernel.answer(CONNECTIONS, &[counters(13), counters(13)]);
        kernel.answer(EXPECTATIONS, &[counters(3)]);
        let setup = Setup::bare(MemoryOptions::new([]), PathBuf::new(), 1);
        let recorder = Recorder::new();
        Self {
            module: Netfilter::new(&setup.env(&MODULE), Box::new(kernel.clone())),
            kernel,
            sink: recorder.clone(),
            recorder,
        }
    }

    fn collect(&mut self) -> Result<(), Failure> {
        let result = self.module.collect(&Cx {
            sink: &*self.sink,
            tick: Tick::read(1),
        });
        self.sink.end_of_tick();
        result
    }

    fn chart(&self, id: &str) -> Option<Recorded> {
        self.recorder.chart(&format!("netfilter.{id}"))
    }
}

/// The dimensions of a chart as `(id, multiplier, divisor, value)`.
fn dimensions_of(chart: &Recorded) -> Vec<(&str, i32, i32, Option<i64>)> {
    chart
        .dimensions
        .iter()
        .map(|d| {
            assert_eq!(d.algorithm, Algorithm::Incremental, "{}", d.id);
            (&*d.id, d.multiplier, d.divisor, d.value)
        })
        .collect()
}

#[test]
fn the_charts_of_connection_tracking() {
    let mut bench = Bench::new();
    bench.collect().unwrap();

    let expected = [
        (
            "netlink_new",
            "Connection Tracker New Connections",
            "connections/s",
            8701,
            vec![("new", 1, 6), ("ignore", -1, 10), ("invalid", -1, 8)],
        ),
        (
            "netlink_changes",
            "Connection Tracker Changes",
            "changes/s",
            8702,
            vec![
                ("insert", 1, 16),
                ("delete", -1, 12),
                ("delete_list", -1, 14),
            ],
        ),
        (
            "netlink_search",
            "Connection Tracker Searches",
            "searches/s",
            8710,
            vec![
                ("searched", 1, 2),
                ("search_restart", -1, 26),
                ("found", 1, 4),
            ],
        ),
        (
            "netlink_errors",
            "Connection Tracker Errors",
            "events/s",
            8705,
            vec![
                ("icmp_error", 1, 24),
                ("insert_failed", -1, 18),
                ("drop", -1, 20),
                ("early_drop", -1, 22),
            ],
        ),
        // one processor only, and its own attribute types
        (
            "netlink_expect",
            "Connection Tracker Expectations",
            "expectations/s",
            8703,
            vec![("created", 1, 2), ("deleted", -1, 3), ("new", 1, 1)],
        ),
    ];
    for (id, title, units, priority, dimensions) in expected {
        let chart = bench.chart(id).unwrap();
        assert_eq!(
            (&*chart.title, &*chart.units, chart.priority),
            (title, units, priority)
        );
        assert_eq!((&*chart.family, chart.kind), ("netlink", ChartType::Line));
        assert_eq!(chart.context, format!("netfilter.{id}"));
        assert_eq!((&*chart.plugin, &*chart.module), ("nfacct.plugin", ""));
        let dimensions: Vec<_> = dimensions
            .into_iter()
            .map(|(id, multiplier, value)| (id, multiplier, 1, Some(value)))
            .collect();
        assert_eq!(dimensions_of(&chart), dimensions, "{id}");
    }
    assert!(bench.chart("nfacct_packets").is_none());
}

#[test]
fn objects_are_dimensions_that_come_and_go() {
    let mut bench = Bench::new();
    bench.collect().unwrap();
    bench
        .kernel
        .answer(OBJECTS, &[object("web in", 5, 4000), object("dns", 1, 60)]);
    bench.collect().unwrap();

    let packets = bench.chart("nfacct_packets").unwrap();
    assert_eq!(
        (&*packets.title, &*packets.units, packets.priority),
        ("Netfilter Accounting Packets", "packets/s", 8906)
    );
    assert_eq!(
        (&*packets.family, packets.kind),
        ("nfacct", ChartType::Stacked)
    );
    assert_eq!(
        dimensions_of(&packets),
        [("web in", 1, 1, Some(5)), ("dns", 1, 1, Some(1))]
    );
    let bytes = bench.chart("nfacct_bytes").unwrap();
    assert_eq!(
        (&*bytes.title, &*bytes.units, bytes.priority),
        ("Netfilter Accounting Bandwidth", "kilobytes/s", 8907)
    );
    assert_eq!(
        dimensions_of(&bytes),
        [("web in", 1, 1000, Some(4000)), ("dns", 1, 1000, Some(60))]
    );

    bench.kernel.answer(OBJECTS, &[object("dns", 2, 120)]);
    bench.collect().unwrap();
    let packets = bench.chart("nfacct_packets").unwrap();
    assert_eq!(dimensions_of(&packets), [("dns", 1, 1, Some(2))]);
}

#[test]
fn what_is_refused_leaves_the_rest() {
    let mut bench = Bench::new();
    bench.kernel.refuse(OBJECTS);
    bench.kernel.refuse(EXPECTATIONS);
    bench.collect().unwrap();
    assert!(bench.chart("netlink_new").is_some());
    assert!(bench.chart("netlink_expect").is_none());

    bench.kernel.refuse(CONNECTIONS);
    assert!(matches!(bench.collect(), Err(Failure::Disable(_))));
}

/// What the daemon refuses would disable the plugin.
#[test]
fn the_daemon_takes_it() {
    let daemon = TestDaemon::new();
    let mut bench = Bench::new();
    bench.sink = nd_plugin::PluginSink::to(daemon.clone());
    bench.kernel.answer(OBJECTS, &[object("web \"in\"", 1, 2)]);
    bench.collect().unwrap();
    bench.collect().unwrap();
    bench.kernel.answer(OBJECTS, &[]);
    bench.collect().unwrap();
    assert!(daemon.charts().len() > 3, "{:?}", daemon.charts());
}
