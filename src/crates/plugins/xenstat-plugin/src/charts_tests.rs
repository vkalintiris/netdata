// SPDX-License-Identifier: GPL-3.0-or-later

use std::{cell::RefCell, rc::Rc, sync::Arc};

use nd_plugin::{
    Algorithm, ChartType, MemoryOptions, ModuleDef, Recorded, Recorder, Setup, Sink, Start, Tick,
};
use nd_plugin_test::TestDaemon;

use super::*;
use crate::snapshot::{Disk, Memory, Snapshot, States, Traffic, Vcpu};

/// Gives what the test put there.
#[derive(Clone, Default)]
struct Fake(Rc<RefCell<Option<Snapshot>>>);

impl Source for Fake {
    fn snapshot(&mut self) -> Option<Snapshot> {
        self.0.borrow().clone()
    }
}

struct Run {
    host: Fake,
    recorder: Arc<Recorder>,
    /// The recorder, unless the test wants another one.
    sink: Arc<dyn Sink>,
    collector: Collector<Fake>,
}

impl Run {
    fn new() -> Self {
        const MODULE: ModuleDef =
            ModuleDef::new("xenstat.plugin", "", Start::Module(|_| unreachable!()));
        let setup: Arc<Setup> = Setup::bare(MemoryOptions::new([]), "".into(), 1);
        let host = Fake::default();
        let collector = Collector::new(&setup.env(&MODULE), host.clone());
        let recorder = Recorder::new();
        Self {
            host,
            sink: recorder.clone(),
            recorder,
            collector,
        }
    }

    fn collect(&mut self, domains: &[Domain]) {
        let host = Host {
            cpus: 8,
            cpu_hz: 2_400_000_000,
            total_memory: 3 << 30,
            free_memory: 1 << 30,
        };
        *self.host.0.borrow_mut() = Some(Snapshot {
            host,
            domains: domains.to_vec(),
        });
        self.tick().unwrap();
    }

    fn tick(&mut self) -> Result<(), Failure> {
        let result = self.collector.collect(&Cx {
            sink: &*self.sink,
            tick: Tick::read(1),
        });
        self.sink.end_of_tick();
        result
    }

    fn chart(&self, id: &str) -> Recorded {
        self.recorder
            .chart(id)
            .unwrap_or_else(|| panic!("no chart {id}: {:?}", self.recorder.live()))
    }
}

const GUEST: &str = "xendomain_web_1_0c5a0f1e-7d2b-4c11-9b3a-2f6de1a90c4";

fn disk(device: u32, read_requests: u64) -> Disk {
    Disk {
        device,
        counters: Some(DiskCounters {
            read_requests,
            ..DiskCounters::default()
        }),
    }
}

fn nic(number: u32, bytes: u64) -> Nic {
    Nic {
        number,
        received: Traffic {
            bytes,
            ..Traffic::default()
        },
        ..Nic::default()
    }
}

fn guest() -> Domain {
    Domain {
        id: 3,
        name: b"web 1".to_vec(),
        uuid: Some("0c5a0f1e-7d2b-4c11-9b3a-2f6de1a90c47".to_owned()),
        states: States {
            blocked: true,
            ..States::default()
        },
        cpu_ns: 5_000,
        memory: Memory {
            current: 512 << 20,
            maximum: Some(1 << 30),
        },
        vcpus: vec![
            Vcpu {
                online: true,
                ns: 3_000,
            },
            Vcpu {
                online: false,
                ns: 0,
            },
            Vcpu {
                online: true,
                ns: 2_000,
            },
        ],
        disks: vec![disk(51728, 20), disk(51712, 10)],
        nics: vec![nic(1, 200), nic(0, 100)],
    }
}

fn dimensions(chart: &Recorded) -> Vec<(&str, i32, i32, Algorithm, Option<i64>)> {
    chart
        .dimensions
        .iter()
        .map(|d| (d.id.as_str(), d.multiplier, d.divisor, d.algorithm, d.value))
        .collect()
}

#[test]
fn the_host_has_four_charts() {
    let mut run = Run::new();
    run.collect(&[guest()]);

    let memory = run.chart("xenstat.mem");
    assert_eq!(
        (
            memory.context.as_str(),
            memory.family.as_str(),
            memory.title.as_str(),
            memory.units.as_str()
        ),
        ("xenstat.mem", "memory", "Memory Usage", "MiB")
    );
    assert_eq!(
        (memory.priority, memory.kind, memory.plugin.as_str()),
        (30003, ChartType::Stacked, "xenstat.plugin")
    );
    assert_eq!(
        dimensions(&memory),
        [
            ("free", 1, MIB, Algorithm::Absolute, Some(1 << 30)),
            ("used", 1, MIB, Algorithm::Absolute, Some(2 << 30)),
        ]
    );
    assert_eq!(run.chart("xenstat.domains").value("domains"), Some(1));
    assert_eq!(run.chart("xenstat.cpus").value("cpus"), Some(8));
    let frequency = run.chart("xenstat.cpu_freq");
    assert_eq!(
        dimensions(&frequency),
        [(
            "frequency",
            1,
            1_000_000,
            Algorithm::Absolute,
            Some(2_400_000_000)
        )]
    );
}

#[test]
fn a_domain_has_charts_named_by_its_name_and_uuid() {
    let mut run = Run::new();
    run.collect(&[guest()]);

    let states = run.chart(&format!("{GUEST}.states"));
    assert_eq!(
        (states.context.as_str(), states.priority),
        ("xendomain.states", 30101)
    );
    assert_eq!(states.value("blocked"), Some(1));
    assert_eq!(states.value("running"), Some(0));
    assert_eq!(states.dimensions.len(), 6);

    let cpu = run.chart(&format!("{GUEST}.cpu"));
    assert_eq!(cpu.title, "CPU Usage (100% = 1 core)");
    assert_eq!(
        dimensions(&cpu),
        [(
            "used",
            100,
            NS_PER_SECOND,
            Algorithm::Incremental,
            Some(5_000)
        )]
    );

    let vcpus = run.chart(&format!("{GUEST}.vcpu"));
    assert_eq!(
        dimensions(&vcpus),
        [
            (
                "vcpu0",
                100,
                NS_PER_SECOND,
                Algorithm::Incremental,
                Some(3_000)
            ),
            (
                "vcpu2",
                100,
                NS_PER_SECOND,
                Algorithm::Incremental,
                Some(2_000)
            ),
        ]
    );

    let memory = run.chart(&format!("{GUEST}.mem"));
    assert_eq!(
        (memory.value("maximum"), memory.value("current")),
        (Some(1 << 30), Some(512 << 20))
    );
}

#[test]
fn disks_and_interfaces_are_numbered_in_the_order_of_their_devices() {
    let mut run = Run::new();
    run.collect(&[guest()]);

    for (position, requests) in [(0, 10), (1, 20)] {
        let chart = run.chart(&format!("{GUEST}.requests_vbd{position}"));
        assert_eq!(chart.title, format!("VBD{position} Requests"));
        assert_eq!(chart.priority, 30300 + position);
        assert_eq!(chart.value("read"), Some(requests));
        assert_eq!(chart.dimension("write").unwrap().multiplier, -1);
    }
    let out_of = run.chart(&format!("{GUEST}.oo_req_vbd1"));
    assert_eq!(
        (out_of.title.as_str(), out_of.priority),
        ("VBD1 'Out Of' Requests", 30201)
    );
    assert_eq!(
        run.chart(&format!("{GUEST}.sectors_vbd0")).context,
        "xendomain.sectors_vbd"
    );

    let bytes = run.chart(&format!("{GUEST}.bytes_network0"));
    assert_eq!(bytes.value("received"), Some(100));
    assert_eq!(
        (
            bytes.dimension("sent").unwrap().multiplier,
            bytes.dimension("sent").unwrap().divisor
        ),
        (-8, 1000)
    );
    for (chart, priority) in [
        ("packets", 30601),
        ("errors", 30601),
        ("drops", 30601),
        ("bytes", 30501),
    ] {
        assert_eq!(
            run.chart(&format!("{GUEST}.{chart}_network1")).priority,
            priority,
            "{chart}"
        );
    }
}

#[test]
fn a_domain_without_a_limit_has_no_maximum() {
    let mut run = Run::new();
    let mut domain = guest();
    domain.memory.maximum = None;
    run.collect(&[domain]);
    let memory = run.chart(&format!("{GUEST}.mem"));
    assert_eq!(
        dimensions(&memory),
        [("current", 1, MIB, Algorithm::Absolute, Some(512 << 20))]
    );
}

#[test]
fn what_is_gone_is_obsolete_also_for_disks_and_interfaces() {
    let mut run = Run::new();
    run.collect(&[guest()]);
    let all = run.recorder.live();
    assert_eq!(all.len(), 4 + 4 + 2 * 3 + 2 * 4);

    run.collect(&[]);
    assert_eq!(
        run.recorder.live(),
        [
            "xenstat.cpu_freq",
            "xenstat.cpus",
            "xenstat.domains",
            "xenstat.mem"
        ]
    );

    // and it comes back
    run.collect(&[guest()]);
    assert_eq!(run.recorder.live(), all);
}

#[test]
fn a_detached_disk_ends_the_last_position() {
    let mut run = Run::new();
    run.collect(&[guest()]);
    let mut domain = guest();
    domain.disks.retain(|disk| disk.device == 51728);
    domain.nics.clear();
    run.collect(&[domain]);

    // The disk that stays moves to the first position: names are positions.
    assert_eq!(
        run.chart(&format!("{GUEST}.requests_vbd0")).value("read"),
        Some(20)
    );
    assert!(run.chart(&format!("{GUEST}.requests_vbd1")).obsolete);
    assert!(run.chart(&format!("{GUEST}.drops_network0")).obsolete);
}

#[test]
fn a_disk_without_statistics_has_no_charts_and_keeps_its_position() {
    let mut run = Run::new();
    run.collect(&[guest()]);
    let mut domain = guest();
    for disk in &mut domain.disks {
        if disk.device == 51712 {
            disk.counters = None;
        }
    }
    run.collect(&[domain]);

    for chart in ["oo_req", "requests", "sectors"] {
        assert!(
            run.chart(&format!("{GUEST}.{chart}_vbd0")).obsolete,
            "{chart}"
        );
        assert!(
            !run.chart(&format!("{GUEST}.{chart}_vbd1")).obsolete,
            "{chart}"
        );
    }
    assert_eq!(
        run.chart(&format!("{GUEST}.requests_vbd1")).value("read"),
        Some(20)
    );
}

#[test]
fn a_processor_that_goes_offline_leaves_the_chart() {
    let mut run = Run::new();
    run.collect(&[guest()]);
    let mut domain = guest();
    domain.vcpus[0].online = false;
    domain.vcpus[1].online = true;
    run.collect(&[domain]);

    let vcpus = run.chart(&format!("{GUEST}.vcpu"));
    let ids: Vec<_> = vcpus.dimensions.iter().map(|d| d.id.as_str()).collect();
    assert_eq!(ids, ["vcpu2", "vcpu1"]);
}

#[test]
fn a_renamed_domain_gets_new_charts() {
    let mut run = Run::new();
    run.collect(&[guest()]);
    let mut domain = guest();
    domain.name = b"db".to_vec();
    run.collect(&[domain]);

    assert!(run.chart(&format!("{GUEST}.cpu")).obsolete);
    assert!(
        !run.chart("xendomain_db_0c5a0f1e-7d2b-4c11-9b3a-2f6de1a90c4.cpu")
            .obsolete
    );
}

#[test]
fn a_failed_look_changes_nothing() {
    let mut run = Run::new();
    run.collect(&[guest()]);
    let before = run.recorder.charts();
    *run.host.0.borrow_mut() = None;
    assert!(matches!(run.tick(), Err(Failure::Skip(_))));
    assert_eq!(run.recorder.charts(), before);
}

#[test]
fn a_domain_that_is_listed_twice_is_taken_once() {
    let mut run = Run::new();
    let mut again = guest();
    again.disks.clear();
    again.nics.clear();
    run.collect(&[guest(), again]);

    assert_eq!(run.chart("xenstat.domains").value("domains"), Some(1));
    let disk = run.chart(&format!("{GUEST}.requests_vbd0"));
    assert!(!disk.obsolete);
    assert_eq!(disk.updates, 1);
    assert_eq!(run.chart(&format!("{GUEST}.cpu")).updates, 1);
}

#[test]
fn a_domain_without_a_uuid_is_counted_and_has_no_charts() {
    let mut run = Run::new();
    let mut domain = guest();
    domain.uuid = None;
    run.collect(&[domain]);

    assert_eq!(run.chart("xenstat.domains").value("domains"), Some(1));
    assert_eq!(run.recorder.live().len(), 4);
}

#[test]
fn a_long_name_is_cut_with_the_uuid() {
    let uuid = "0c5a0f1e-7d2b-4c11-9b3a-2f6de1a90c47";
    let long = type_id(&[b'a'; 180], uuid);
    assert_eq!(long.len(), 199);
    assert_eq!(
        long,
        format!("xendomain_{}_{}", "a".repeat(180), &uuid[..8])
    );
    // not inside of a character
    let wide = type_id("\u{e9}".repeat(120).as_bytes(), uuid);
    assert_eq!(wide, format!("xendomain_{}", "\u{e9}".repeat(94)));
}

#[test]
fn a_position_that_another_device_takes_starts_its_rates_again() {
    let mut run = Run::new();
    run.collect(&[guest()]);
    run.collect(&[guest()]);
    assert_eq!(run.chart(&format!("{GUEST}.requests_vbd0")).restarts, 0);

    let mut domain = guest();
    domain.disks.retain(|disk| disk.device == 51728);
    domain.nics.retain(|nic| nic.number == 1);
    run.collect(&[domain]);
    assert_eq!(run.chart(&format!("{GUEST}.requests_vbd0")).restarts, 1);
    assert_eq!(run.chart(&format!("{GUEST}.bytes_network0")).restarts, 1);
}

/// What the daemon refuses would disable the plugin.
#[test]
fn the_daemon_takes_it() {
    let daemon = TestDaemon::new();
    let mut run = Run::new();
    run.sink = nd_plugin::PluginSink::to(daemon.clone());
    run.collect(&[guest()]);
    run.collect(&[guest()]);
    run.collect(&[]);
    let of_guest = |id: &String| id.starts_with(GUEST);
    assert!(daemon.charts().iter().any(of_guest));
    assert!(!daemon.charts().iter().all(of_guest));
}
