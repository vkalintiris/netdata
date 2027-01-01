// SPDX-License-Identifier: GPL-3.0-or-later
use std::path::Path;

use nd_collect_framework::perf::{CounterType, FakeObject};

use super::*;
use crate::modules::windows::Rig;

/// The numbers of one process: each counter has `value`, the shares 25 of 100, and the id is `pid`.
fn object(at: usize, processes: &[(&str, u64, u64)]) -> FakeObject {
    let mut object = FakeObject::new(OBJECTS[at].name);
    for counter in OBJECTS[at].counters {
        if counter.starts_with('%') {
            object = object.counter(counter, CounterType::RAW_FRACTION);
            object = object.counter("Not Displayed", CounterType::RAW_BASE);
        } else {
            object = object.counters(&[counter]);
        }
    }
    for (name, pid, value) in processes {
        let values: Vec<u64> = OBJECTS[at]
            .counters
            .iter()
            .flat_map(|counter| match *counter {
                "Process ID" => vec![*pid],
                _ if counter.starts_with('%') => vec![25, 100],
                _ => vec![*value],
            })
            .collect();
        object = object.instance(name, &values);
    }
    object
}

fn start(processes: &[(&str, u64, u64)]) -> Rig {
    let rig = Rig::start(&MODULE, Path::new(""), []).unwrap();
    set(&rig, processes);
    rig
}

fn set(rig: &Rig, processes: &[(&str, u64, u64)]) {
    let objects = (0..OBJECTS.len()).map(|at| object(at, processes));
    rig.setup.shared.machine.set(objects);
}

fn value(rig: &Rig, chart: &str, dimension: &str) -> Option<i64> {
    let chart = rig.recorder.chart(&format!("netframework.{chart}"));
    chart.expect("a chart").value(dimension)
}

#[test]
fn a_program_has_every_chart_of_the_tables() {
    let mut rig = start(&[("_Global_", 0, 9), ("app", 7, 5)]);
    rig.collect().unwrap();

    let defs = || TABLES.iter().flat_map(|table| table.iter());
    assert_eq!(rig.recorder.live().len(), defs().count());
    for (def, priority) in defs().zip(21036..) {
        let id = format!("netframework.{}", def.id.replace("{}", "app"));
        let chart = rig.recorder.chart(&id).expect(def.id);
        assert_eq!(chart.priority, priority, "{id}");
        assert_eq!(chart.module, "PerflibNetFramework");
        assert_eq!(chart.label("process"), Some("app"));
        assert_eq!(chart.dimensions.len(), def.dims.len(), "{id}");
        assert!(chart.dimensions.iter().all(|d| d.value.is_some()), "{id}");
    }
    // a share of the numbers to their base, in percent
    assert_eq!(value(&rig, "app_clrjit_time", "time"), Some(250_000));
}

#[test]
fn processes_of_one_name_are_added_up_and_their_changes_make_no_spike() {
    let mut rig = start(&[("app", 1, 10), ("app", 2, 100)]);
    rig.collect().unwrap();
    // gauges are added, the depth of the stack is the larger one, and what grows has not grown yet
    assert_eq!(
        value(
            &rig,
            "app_clrinterop_com_callable_wrappers",
            "com_callable_wrappers"
        ),
        Some(110)
    );
    assert_eq!(
        value(&rig, "app_clrsecurity_stack_walk_depth", "stack"),
        Some(100)
    );
    let thrown = |rig: &Rig| value(rig, "app_clrexception_thrown", "exceptions");
    assert_eq!(thrown(&rig), Some(0));

    set(&rig, &[("app", 1, 13), ("app", 2, 104)]);
    rig.after(1).unwrap();
    assert_eq!(thrown(&rig), Some(7));

    // the first process ends: the second is now the only one of the name, with a number far above that of the first
    set(&rig, &[("app", 2, 106)]);
    rig.after(1).unwrap();
    assert_eq!(thrown(&rig), Some(7));
    set(&rig, &[("app", 2, 109)]);
    rig.after(1).unwrap();
    assert_eq!(thrown(&rig), Some(10));

    // another process takes its place
    set(&rig, &[("app", 3, 5000)]);
    rig.after(1).unwrap();
    assert_eq!(thrown(&rig), Some(10));
    let chart = rig.recorder.chart("netframework.app_clrexception_thrown");
    assert!(chart.unwrap().restarts > 0);
}

#[test]
fn memory_charts_name_the_process_when_there_is_one() {
    let mut rig = start(&[("app", 41, 1)]);
    rig.collect().unwrap();
    let label = |rig: &Rig, chart: &str| {
        let chart = rig.recorder.chart(&format!("netframework.{chart}"));
        chart.unwrap().label("process_id").map(String::from)
    };
    let memory = "app_clrmemory_gc_handles";
    assert_eq!(label(&rig, memory).as_deref(), Some("41"));
    assert_eq!(label(&rig, "app_clrjit_methods"), None);

    set(&rig, &[("app", 41, 1), ("app", 42, 1)]);
    rig.after(1).unwrap();
    assert_eq!(label(&rig, memory), None);
}

#[test]
fn a_program_that_ends_takes_its_charts_and_a_missing_object_takes_none() {
    let mut rig = start(&[("app", 1, 1), ("My Tool?x", 2, 1)]);
    rig.collect().unwrap();
    assert_eq!(rig.recorder.live().len(), 98);
    let live = rig.recorder.live();
    assert!(
        live.contains(&"netframework.My_Tool_x_clrjit_methods".into()),
        "{live:?}"
    );

    set(&rig, &[("app", 1, 1)]);
    rig.after(1).unwrap();
    assert_eq!(rig.recorder.live().len(), 49);

    rig.setup.shared.machine.set([]);
    rig.after(1).unwrap();
    assert_eq!(rig.recorder.live().len(), 49);
    let chart = rig
        .recorder
        .chart("netframework.app_clrjit_methods")
        .unwrap();
    assert_eq!(chart.updates, 2);
}
