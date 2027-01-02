// SPDX-License-Identifier: GPL-3.0-or-later
//! Charts as tables: when they appear, end and come back, and dimensions that are known only at runtime.

use std::{collections::HashMap, sync::Arc};

use nd_collect_framework::{
    ChartDef, Charts, Cx, Env, Factor, Failure, Instance, MemoryOptions, ModuleDef, Recorder,
    Setup, Start, Switch, Tick, Toggle, Value, Var, dim, dyn_dim,
};

use crate::module;

#[derive(Default)]
struct Pool {
    used: u64,
    faults: Option<u64>,
    block: i32,
    limit: Option<f64>,
}

static POOL: [ChartDef<Pool>; 2] = [
    ChartDef {
        type_id: "pool",
        id: "{}",
        context: "{}pool.used",
        family: "{}",
        title: "Used",
        units: "MiB",
        priority: 10,
        device_option: "used",
        dims: &[
            nd_collect_framework::Dim {
                multiplier: Factor::Of(|p| p.block),
                ..dim("used").absolute(|p| p.used.into())
            },
            dim("faults").incremental(|p| Value::or_absent(p.faults)),
        ],
        vars: &[Var {
            name: "limit",
            get: |p| p.limit,
        }],
        ..ChartDef::AREA
    },
    ChartDef {
        type_id: "pool_faults",
        id: "{}",
        context: "{}pool.faults",
        family: "{}",
        title: "Faults",
        units: "faults/s",
        priority: 11,
        switch: Switch::OnDemand("faults", Toggle::Auto),
        when: Some(|p| p.faults.is_some_and(|faults| faults > 0)),
        dims: &[dim("faults").incremental(|p| Value::or_gap(p.faults))],
        ..ChartDef::LINE
    },
];

static CLASSES: ChartDef<()> = ChartDef {
    type_id: "test",
    id: "classes",
    family: "test",
    title: "Classes",
    units: "events/s",
    ..ChartDef::STACKED
};

const MODULE: ModuleDef = module("test", Start::Module(|_| Err(Failure::disable("not used"))));

struct Bench {
    recorder: Arc<Recorder>,
    options: Arc<MemoryOptions>,
    env: Env,
    tick: Tick,
}

impl Bench {
    fn new(options: &[(&str, &str, &str)]) -> Self {
        let options = MemoryOptions::new(options.iter().copied());
        Self {
            recorder: Recorder::new(),
            env: Setup::bare(options.clone(), "".into(), 1).env(&MODULE),
            options,
            tick: Tick::read(1),
        }
    }
    fn cx(&self) -> Cx<'_> {
        Cx {
            sink: &*self.recorder,
            tick: self.tick,
        }
    }
    fn pool(&self) -> Charts<Pool> {
        self.env.table(&POOL).charts(Instance::new("a b"))
    }
}

#[test]
fn charts_appear_when_there_is_something_to_show() {
    let bench = Bench::new(&[]);
    let mut charts = bench.pool();
    let mut pool = Pool {
        used: 5,
        faults: None,
        block: 4096,
        limit: Some(1.5),
    };
    charts.update(&bench.cx(), &pool);
    // the space is not good for an id, but for a name of a family it is
    let used = bench.recorder.chart("pool.a b").unwrap();
    assert_eq!((&*used.family, &*used.context), ("a b", "pool.used"));
    assert_eq!(used.dimensions.len(), 1);
    assert_eq!(used.dimensions[0].multiplier, 4096);
    assert_eq!(used.variables["limit"], 1.5);
    assert!(bench.recorder.chart("pool_faults.a b").is_none());

    pool.faults = Some(0);
    charts.update(&bench.cx(), &pool);
    let used = bench.recorder.chart("pool.a b").unwrap();
    assert_eq!((used.value("faults"), used.updates), (Some(0), 2));
    assert!(bench.recorder.chart("pool_faults.a b").is_none());

    pool.faults = Some(1);
    charts.update(&bench.cx(), &pool);
    assert!(bench.recorder.chart("pool_faults.a b").is_some());

    // a dimension that was there gets a gap, and a chart without any value no update
    pool.faults = None;
    charts.update(&bench.cx(), &pool);
    let used = bench.recorder.chart("pool.a b").unwrap();
    assert_eq!((used.value("faults"), used.updates), (None, 4));
    let faults = bench.recorder.chart("pool_faults.a b").unwrap();
    assert_eq!((faults.value("faults"), faults.updates), (Some(1), 1));
}

#[test]
fn an_id_from_any_name_is_sanitized_as_a_whole() {
    let bench = Bench::new(&[("all:test", "faults", "yes")]);
    let pool = Pool {
        faults: Some(1),
        ..Pool::default()
    };
    for (name, id) in [(r"!a b\c?", "_a_b/c_"), ("Büro 1", "Büro_1")] {
        let instance = Instance::new(name).sanitized();
        let mut charts = bench.env.table(&POOL).charts(instance);
        charts.update(&bench.cx(), &pool);
        for type_id in ["pool", "pool_faults"] {
            let id = format!("{type_id}.{id}");
            assert!(bench.recorder.chart(&id).is_some(), "{id}");
        }
    }
}

#[test]
fn an_explicit_yes_does_not_wait() {
    let bench = Bench::new(&[("all:test", "faults", "yes")]);
    let pool = Pool {
        faults: Some(0),
        ..Pool::default()
    };
    bench.pool().update(&bench.cx(), &pool);
    assert!(bench.recorder.chart("pool_faults.a b").is_some());
}

#[test]
fn a_device_overrides_options_and_registers_none() {
    let bench = Bench::new(&[("all:test:x", "used", "no")]);
    let table = bench.env.table(&POOL);
    let device = |name| {
        let options = bench.env.options().device(name).only_if_set();
        table.for_device(&options).charts(Instance::new(name))
    };
    device("x").update(&bench.cx(), &Pool::default());
    device("y").update(&bench.cx(), &Pool::default());
    assert_eq!(bench.recorder.live(), ["pool.y"]);
    assert!(bench.options.section("all:test:y").is_empty());
    let registered = bench.options.section("all:test");
    assert_eq!(registered, [("faults".into(), "auto".into())]);
}

#[test]
fn charts_end_and_come_back() {
    let bench = Bench::new(&[]);
    let mut charts = bench.pool();
    charts.update(&bench.cx(), &Pool::default());
    let reading = charts.reading("{}pool.used", "used");
    assert_eq!(reading.get(), 0.0);
    assert!(charts.reading("{}pool.used", "faults").is_none());

    charts.obsolete();
    assert!(bench.recorder.live().is_empty());
    charts.update(&bench.cx(), &Pool::default());
    assert_eq!(bench.recorder.live(), ["pool.a b"]);

    // removed by the daemon: one update is lost
    bench.recorder.remove("pool.a b");
    charts.update(&bench.cx(), &Pool::default());
    charts.update(&bench.cx(), &Pool::default());
    assert_eq!(bench.recorder.chart("pool.a b").unwrap().updates, 1);

    // a new name keeps the chart, a new id does not
    charts.set_instance(Instance::new("a b").name("fast").label("k", "v"));
    let chart = bench.recorder.chart("pool.a b").unwrap();
    assert_eq!((&*chart.name, chart.updates), ("pool.fast", 1));
    assert_eq!((chart.label("k"), chart.update_every), (Some("v"), 1));
    charts.set_instance(Instance::new("c"));
    assert!(bench.recorder.live().is_empty());
    charts.update(&bench.cx(), &Pool::default());
    assert_eq!(bench.recorder.live(), ["pool.c"]);
}

#[test]
fn dynamic_dimensions_follow_what_is_given() {
    let bench = Bench::new(&[]);
    let mut chart = bench.env.dynamic(&CLASSES).chart(Instance::default());
    let mut update = |dims: &[(&str, &str, i64)]| {
        chart.update(
            &bench.cx(),
            dims.iter()
                .map(|(id, name, value)| dyn_dim(id).named(name).incremental(*value)),
        );
        let chart = bench.recorder.chart("test.classes")?;
        let dims = chart.dimensions.iter();
        let dims = dims.map(|dim| format!("{}={}:{:?}", dim.id, dim.name, dim.value));
        (!chart.obsolete).then(|| dims.collect::<Vec<_>>().join(" "))
    };
    assert_eq!(update(&[]), None);
    let first = update(&[("a", "", 1), ("b", "", 2), ("c", "", 3)]);
    assert_eq!(first.unwrap(), "a=a:Some(1) b=b:Some(2) c=c:Some(3)");
    // another order, one new, one gone, one with another name
    let second = update(&[("d", "", 4), ("c", "C", 5), ("a", "", 6)]);
    assert_eq!(second.unwrap(), "a=a:Some(6) c=C:Some(5) d=d:Some(4)");
    assert_eq!(update(&[]), None);
    assert_eq!(update(&[("a", "", 1)]).unwrap(), "a=a:Some(1)");
}

/// Enough dimensions that they are found by an index when their order changes.
#[test]
fn many_dynamic_dimensions_in_any_order() {
    let bench = Bench::new(&[]);
    let mut chart = bench.env.dynamic(&CLASSES).chart(Instance::default());
    let ids: Vec<String> = (0..100).map(|at| at.to_string()).collect();
    let mut update = |order: &[usize]| {
        let dims = order
            .iter()
            .map(|at| dyn_dim(&ids[*at]).absolute(i64::try_from(*at).unwrap()));
        chart.update(&bench.cx(), dims);
        let chart = bench.recorder.chart("test.classes").unwrap();
        for dim in &chart.dimensions {
            assert_eq!(dim.value, Some(dim.id.parse().unwrap()), "{}", dim.id);
        }
        chart.dimensions.len()
    };
    let all: Vec<usize> = (0..80).collect();
    assert_eq!(update(&all), 80);
    let backwards: Vec<usize> = (0..100).rev().collect();
    assert_eq!(update(&backwards), 100);
    // some go, and the places of the others change
    let odd: Vec<usize> = (0..100).filter(|at| at % 2 == 1).collect();
    assert_eq!(update(&odd), 50);
    assert_eq!(update(&backwards), 100);
}

/// Removing them one by one would move the others each time.
#[test]
fn half_of_many_dimensions_change() {
    const MANY: i64 = 20_000;
    let bench = Bench::new(&[]);
    let mut chart = bench.env.dynamic(&CLASSES).chart(Instance::default());
    let ids: Vec<String> = (0..2 * MANY).map(|id| id.to_string()).collect();
    let mut update = |numbers: &[i64]| {
        let dims = numbers.iter().zip(1000_i64..).map(|(number, value)| {
            dyn_dim(&ids[usize::try_from(*number).unwrap()]).absolute(value)
        });
        chart.update(&bench.cx(), dims);
        let chart = bench.recorder.chart("test.classes").unwrap();
        assert_eq!(chart.dimensions.len(), numbers.len());
        // each has its own value, wherever it is now
        let expected: HashMap<&str, i64> = numbers
            .iter()
            .zip(1000..)
            .map(|(number, value)| (&*ids[usize::try_from(*number).unwrap()], value))
            .collect();
        for dimension in &chart.dimensions {
            assert_eq!(dimension.value, expected.get(&*dimension.id).copied());
        }
    };
    let all: Vec<i64> = (0..MANY).collect();
    update(&all);
    let half: Vec<i64> = (0..MANY).map(|id| id + id % 2 * MANY).collect();
    update(&half);
    update(&all);
}

/// Names come from servers and firmware, and the daemon ends a plugin that sends an empty one.
#[test]
fn what_has_no_name_is_left_out() {
    let setup = Setup::bare(MemoryOptions::new([]), "".into(), 1);
    let env = setup.env(&module("pool", Start::Module(|_| panic!("not used"))));
    let recorder = Recorder::new();
    let cx = Cx {
        sink: &*recorder,
        tick: Tick::read(1),
    };
    let table = env.table(&POOL);
    table
        .charts(Instance::new(""))
        .update(&cx, &Pool::default());
    assert_eq!(recorder.live(), Vec::<String>::new());

    let mut classes = env.dynamic(&CLASSES).chart(Instance::default());
    let class = |id| dyn_dim(id).absolute(1_i64);
    classes.update(&cx, [class("")]);
    assert_eq!(recorder.live(), Vec::<String>::new());
    classes.update(&cx, [class(""), class("a")]);
    let chart = recorder.chart("test.classes").unwrap();
    assert_eq!(chart.dimensions.len(), 1);
}
