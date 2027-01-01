// SPDX-License-Identifier: GPL-3.0-or-later
use std::path::Path;

use nd_collect_framework::{
    Algorithm, ChartType,
    perf::{CounterType, FakeObject},
};

use super::*;
use crate::modules::windows::Rig;

fn start() -> Rig {
    Rig::start(&MODULE, Path::new(""), []).unwrap()
}

fn object(of: &Object) -> FakeObject {
    FakeObject::new(of.name).counters(of.counters)
}

/// The value that the counter at this place of its object has in [`charts_are_those_of_c`].
fn numbered(of: &Object, times: u64) -> Vec<u64> {
    (0..of.counters.len() as u64)
        .map(|at| (100 + at) * times)
        .collect()
}

/// One object of all, each with one instance `x`. At the second time the counters that are turned into rates or averages
/// have grown by their number.
fn one_of_each(second: bool) -> Vec<FakeObject> {
    let mut objects = Vec::new();
    for kind in &KINDS {
        let mut values = numbered(&kind.object, 1);
        let mut fake = FakeObject::new(kind.object.name);
        for name in kind.object.counters {
            fake = if name.ends_with("Latency") {
                fake.counter(name, CounterType::AVERAGE_TIMER)
                    .counter("base", CounterType::AVERAGE_BASE)
            } else {
                fake.counters(&[name])
            };
        }
        // an average time of as many microseconds, over two operations
        for at in (0..kind.object.counters.len()).rev() {
            if kind.object.counters[at].ends_with("Latency") {
                let (ticks, operations) = if second { (values[at] * 20, 2) } else { (0, 0) };
                values[at] = ticks;
                values.insert(at + 1, operations);
            }
        }
        objects.push(fake.instance("x", &values));
    }
    objects.push(object(&HEALTH).row(&numbered(&HEALTH, 1)));
    let times = if second { 2 } else { 1 };
    let processor = numbered(&PROCESSORS, times);
    objects.push(object(&PROCESSORS).instance("x:Hv VP 0", &processor));
    objects
}

/// The charts of C: `table|type priority kind [units] dimension=value*multiplier/divisor`, with `+` for a rate.
/// Three charts of the storage differ, where C shows the running sum of an average or a rate: the queue length, the
/// normalized throughput and the replenishment of the quota.
const OF_C: &str = include_str!("of_c.txt");

#[test]
fn charts_are_those_of_c() {
    let mut rig = start();
    for second in [false, true] {
        rig.setup.shared.machine.set(one_of_each(second));
        rig.after(5).unwrap();
    }

    let charts = rig.recorder.charts();
    assert_eq!(charts.len(), OF_C.lines().count());
    for line in OF_C.lines() {
        let (table, line) = line.split_once('|').unwrap();
        let (chart_type, about) = line.split_once(' ').unwrap();
        let id = match table {
            "health" => "vms_health.hyperv_health_status".into(),
            _ => format!("{chart_type}.x"),
        };
        let chart = charts.get(&id).expect(&id);

        let kind = match chart.kind {
            ChartType::Line => "line",
            ChartType::Area => "area",
            ChartType::Stacked => "stacked",
            other => panic!("{id}: {other:?}"),
        };
        let mut is = format!("{} {kind} [{}]", chart.priority, chart.units);
        for dimension in &chart.dimensions {
            let rate = match dimension.algorithm {
                Algorithm::Absolute => "",
                Algorithm::Incremental => "+",
                other => panic!("{id}: {other:?}"),
            };
            let value = dimension.value.expect(&id);
            is += &format!(
                " {}={value}*{}/{}{rate}",
                dimension.id, dimension.multiplier, dimension.divisor
            );
        }
        is += &format!(" | {}", chart.title);
        assert_eq!(is, about, "{id}");

        let context = match table {
            "health" => "hyperv.vms_health".into(),
            _ => format!("hyperv.{chart_type}"),
        };
        assert_eq!((&*chart.context, &*chart.family), (&*context, "hyperv"));
        assert_eq!(
            (&*chart.plugin, &*chart.module, chart.update_every),
            ("windows.plugin", "PerflibHyperV", 1),
            "{id}"
        );
        let label = match table {
            "memory" | "vid_partition" | "processor" => Some("vm_name"),
            "storage_device" => Some("vm_storage_device"),
            "switch" => Some("vswitch"),
            "network_adapter" => Some("vm_net_interface"),
            _ => None,
        };
        let labels: Vec<_> = chart.labels.iter().map(|l| (&*l.name, &*l.value)).collect();
        assert_eq!(
            labels,
            label
                .map(|name| (name, "x"))
                .into_iter()
                .collect::<Vec<_>>()
        );
    }
}

/// Two samples of a disk that a machine reads from, while `Get-Counter` showed these numbers.
#[test]
fn the_storage_of_a_real_machine_is_as_windows_shows_it() {
    let folder = Path::new(env!("CARGO_MANIFEST_DIR")).join("../perfdata/tests/recorded");
    let file = |name: &str| std::fs::read(folder.join(name)).unwrap();
    let mut rig = start();
    for block in ["hyperv-storage.1.perf", "hyperv-storage.2.perf"] {
        let machine = &rig.setup.shared.machine;
        machine.replay(file(block), file("names-d1dd4e2d.names"));
        rig.after(5).unwrap();
    }

    let charts = rig.recorder.charts();
    let disk = |kind: &str, dimension: &str| {
        let id = format!("vm_storage_device_{kind}.C:-us-lab-guest.vhdx");
        let chart = charts.get(&id).expect(&id);
        chart.value(dimension).unwrap()
    };
    // Get-Counter, a moment earlier: 0.0229 and 0.0204 requests on average, each of 3.4 and 3.0 ms
    assert!((22..=24).contains(&disk("queue_length", "device")));
    assert!((20..=22).contains(&disk("queue_length", "lower")));
    assert_eq!(disk("latency", "device"), 3_360);
    assert_eq!(disk("latency", "lower"), 3_000);
    // there is no quota, but the counter is there, and its name is found
    assert_eq!(disk("io_quota_replenishment_rate", "replenishment"), 0);
}

fn memory(names: &[&str]) -> FakeObject {
    let memory = &KINDS[0].object;
    let values = numbered(memory, 1);
    names
        .iter()
        .fold(object(memory), |fake, name| fake.instance(name, &values))
}

fn adapters(names: &[&str]) -> FakeObject {
    let adapter = &KINDS[5].object;
    let values = numbered(adapter, 1);
    names
        .iter()
        .fold(object(adapter), |fake, name| fake.instance(name, &values))
}

#[test]
fn ids_are_made_as_in_c_and_only_memory_has_a_total() {
    let mut rig = start();
    rig.setup.shared.machine.set([
        memory(&["Web 1 (a=b)", "_Total"]),
        adapters(&[r"net\one", "_Total"]),
    ]);
    rig.collect().unwrap();

    let chart = |id| rig.recorder.chart(id).expect(id);
    let machine = chart("vm_memory_physical.Web_1_(a_b)");
    assert_eq!(machine.label("vm_name"), Some("Web 1 (a:b)"));
    chart("vm_memory_physical._Total");
    chart("vm_net_interface_traffic.net/one");
    assert!(
        rig.recorder
            .chart("vm_net_interface_traffic._Total")
            .is_none()
    );
}

#[test]
fn an_instance_that_is_gone_keeps_its_charts_for_a_while() {
    let mut rig = start();
    let machine = rig.setup.shared.machine.clone();
    machine.set([memory(&["a", "b"])]);
    rig.collect().unwrap();
    let of_b = "vm_memory_physical.b";
    let b = |rig: &Rig| rig.recorder.chart(of_b).unwrap();

    // `b` is gone, and comes back before it is forgotten: once more no rate
    for _ in 0..11 {
        machine.set([memory(&["a"])]);
        rig.after(5).unwrap();
    }
    assert!(!b(&rig).obsolete);
    machine.set([memory(&["a", "b"])]);
    rig.after(5).unwrap();
    assert_eq!((b(&rig).updates, b(&rig).restarts), (2, 2));

    // a machine without the object has no instances
    for collection in 1..=12 {
        machine.set([]);
        rig.after(5).unwrap();
        assert_eq!(b(&rig).obsolete, collection == 12, "{collection}");
    }
    assert!(rig.recorder.live().is_empty());
}

#[test]
fn the_processors_of_a_machine_are_added_up() {
    let mut rig = start();
    let machine = rig.setup.shared.machine.clone();
    let processors = |rows: &[(&str, u64)]| {
        let all = object(&PROCESSORS).instance("_Total", &[999_999; 4]);
        rows.iter().fold(all, |fake, (name, total)| {
            fake.instance(name, &[*total, 1, 1, 1])
        })
    };
    let mut collect = |rows: &[(&str, u64)]| {
        machine.set([processors(rows)]);
        rig.after(5).unwrap();
        let chart = rig.recorder.chart("vm_cpu_usage.a").unwrap();
        (chart.value("usage").unwrap(), chart.restarts)
    };

    let (first, restarts) = collect(&[("a:Hv VP 0", 1000), ("a:Hv VP 1", 5000), ("b:Hv VP 0", 7)]);
    assert_eq!(first, 0);
    assert_eq!(
        collect(&[("a:Hv VP 0", 1300), ("a:Hv VP 1", 5020)]),
        (320, restarts)
    );
    // a processor that is added brings its past with it, one that is removed takes it: neither is a jump
    let added = [
        ("a:Hv VP 0", 1310),
        ("a:Hv VP 1", 5020),
        ("a:Hv VP 2", 800_000),
    ];
    assert_eq!(collect(&added), (330, restarts));
    assert_eq!(collect(&[("a:Hv VP 0", 1311)]), (331, restarts));
    // the machine started again: no rate for this collection
    assert_eq!(collect(&[("a:Hv VP 0", 2)]), (331, restarts + 1));
    assert_eq!(collect(&[("a:Hv VP 0", 12)]), (341, restarts + 1));
}

#[test]
fn what_a_machine_lacks_is_a_gap() {
    let mut rig = start();
    // no role: nothing
    rig.collect().unwrap();
    assert!(rig.recorder.live().is_empty());

    let some = |name, counters: &[&str]| {
        FakeObject::new(name)
            .counters(counters)
            .instance("a:Hv VP 0", &[1, 1])
    };
    rig.setup.shared.machine.set([
        some(KINDS[0].object.name, &["Current Pressure"]),
        some(PROCESSORS.name, &["% Total Run Time"]),
    ]);
    // names are read again at most once a minute
    rig.after(60).unwrap();

    assert_eq!(
        rig.recorder.live(),
        ["vm_cpu_usage.a", "vm_memory_pressure_current.a:Hv_VP_0"]
    );
}
