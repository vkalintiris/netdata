// SPDX-License-Identifier: GPL-3.0-or-later
//! The framework with small modules.

use std::{
    collections::HashMap,
    fs,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering::Relaxed},
    },
    time::{Duration, Instant},
};

use nd_collect_framework::{
    Attribute, ChartDef, Charts, Cx, Env, Every, Factor, Failure, Instance, KeptFile, Key, Keys,
    MemoryOptions, Module, ModuleDef, Recorder, Separators, Setup, Start, Switch, Tick, Toggle,
    Value, Var, dim, dyn_dim, start,
};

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

/// A module below a switch that all of them share.
const fn module(name: &'static str, start: Start) -> ModuleDef {
    ModuleDef {
        master_switch: Some(("plugins", "all")),
        switch_section: "all",
        own_section: "",
        ..ModuleDef::new("test.plugin", name, start)
    }
}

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
fn dynamic_dimensions() {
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

#[test]
fn files_are_read_again() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("file");
    assert!(KeptFile::open(&path).is_err());
    let long = "0123456789\n".repeat(5000);
    fs::write(&path, &long).unwrap();
    let mut file = KeptFile::open(&path).unwrap();
    assert_eq!(file.read().unwrap(), long);
    fs::write(&path, b"short \xff\n").unwrap();
    assert_eq!(file.read().unwrap(), "short \u{fffd}\n");
    fs::write(&path, "").unwrap();
    assert_eq!(file.read().unwrap(), "");
}

#[test]
fn an_attribute_that_fails_is_left_alone_for_a_minute() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("speed");
    let mut speed = Attribute::new(&path);
    let at = Duration::from_secs;
    assert_eq!(speed.number(at(5)), None);
    fs::write(&path, " 1000\n").unwrap();
    assert_eq!(speed.number(at(64)), None);
    assert_eq!(speed.number(at(65)), Some(1000));
    fs::write(&path, "-1\n").unwrap();
    assert_eq!(speed.number(at(66)), Some(0));
    let mut kept = Attribute::new(&path).keep_open(true);
    assert_eq!(kept.read(at(1), str::len), Some(2));
    fs::write(&path, "12345\n").unwrap();
    assert_eq!(kept.read(at(2), str::len), Some(5));
}

#[test]
fn an_attribute_that_worked_is_tried_again_at_once() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("capacity");
    let mut capacity = Attribute::new(&path);
    let at = Duration::from_secs;
    fs::write(&path, "80").unwrap();
    assert_eq!(capacity.number(at(0)), Some(80));

    // one failure, or four in a row
    for failures in [1, 4] {
        fs::remove_file(&path).unwrap();
        for second in 1..=failures {
            assert_eq!(capacity.number(at(second)), None);
        }
        fs::write(&path, "79").unwrap();
        assert_eq!(capacity.number(at(failures + 1)), Some(79));
    }

    // the fifth in a row makes it wait, and each retry that fails waits again
    fs::remove_file(&path).unwrap();
    for second in [10, 11, 12, 13, 14, 74] {
        assert_eq!(capacity.number(at(second)), None);
    }
    fs::write(&path, "78").unwrap();
    assert_eq!(capacity.number(at(133)), None);
    assert_eq!(capacity.number(at(134)), Some(78));
    // and it starts over
    fs::remove_file(&path).unwrap();
    assert_eq!(capacity.number(at(135)), None);
    fs::write(&path, "77").unwrap();
    assert_eq!(capacity.number(at(136)), Some(77));
}

#[test]
fn words() {
    let separators = Separators::new(":|");
    let words: Vec<_> = separators.words(" a:b| \tç,d\r").collect();
    assert_eq!(words, ["a", "b", "ç,d"]);
    assert_eq!(separators.words(" : ").next(), None);
    assert_eq!(separators.first(" x y z"), Some(["x", "y"]));
    assert_eq!(separators.first::<3>("x y"), None);
}

#[test]
fn keys() {
    #[derive(Default, Debug, PartialEq)]
    struct Memory {
        free: u64,
        total: Option<u64>,
    }
    static KEYS: [Key<Memory>; 2] = [
        ("MemFree", |m, value| m.free = value),
        ("MemTotal", |m, value| m.total = Some(value)),
    ];
    let mut keys = Keys::new(&KEYS);
    let mut read = |text| {
        let mut memory = Memory::default();
        let found = keys.read_lines(&mut memory, text, &Separators::new(":"));
        (memory.free, memory.total, found)
    };
    for _ in 0..2 {
        let text = "MemTotal:  100 kB\nOther: 5 kB\nMemFree: 7 kB\n";
        assert_eq!(read(text), (7, Some(100), 2));
    }
    assert_eq!(read("MemFree: 8 kB\nMemTotal:\n"), (8, None, 1));
}

#[test]
fn something_that_is_done_seldom() {
    let mut every = Every::new(5);
    let due = |seconds: &u64| {
        let tick = Tick {
            now: seconds * 1_000_000 + 300_000,
            ..Tick::read(1)
        };
        every.due(&tick)
    };
    let seconds = [103, 104, 105, 106, 109, 117, 118, 120];
    let done: Vec<u64> = seconds.into_iter().filter(due).collect();
    assert_eq!(done, [103, 105, 117, 120]);
}

static RUNS: AtomicUsize = AtomicUsize::new(0);

#[test]
fn modules_run_and_stop() {
    struct Good;
    impl Module for Good {
        fn collect(&mut self, cx: &Cx<'_>) -> Result<(), Failure> {
            cx.sink.host_variable("good", 1.0);
            Ok(())
        }
    }
    struct Bad;
    impl Module for Bad {
        fn collect(&mut self, _: &Cx<'_>) -> Result<(), Failure> {
            RUNS.fetch_add(1, Relaxed);
            panic!("a bug");
        }
    }
    let modules = [
        module("bad", Start::Module(|_| Ok(Box::new(Bad)))),
        module("good", Start::Module(|_| Ok(Box::new(Good)))),
        module("off", Start::Module(|_| panic!("it is off"))),
        ModuleDef {
            thread: "loop",
            ..module(
                "loop",
                Start::Loop(|env| {
                    let env = env.clone();
                    Ok(Box::new(move |worker| {
                        env.spawn("beside", |worker| {
                            worker.stop.sleep(Duration::from_secs(1000));
                        });
                        worker.stop.sleep(Duration::from_secs(1000));
                    }))
                }),
            )
        },
    ];
    let options = MemoryOptions::new([("all", "off", "no")]);
    let setup = Setup::bare(options, "".into(), 1);
    let recorder = Recorder::new();
    let running = start(&modules, &setup, recorder.clone());
    let jobs = |name| {
        let jobs = running.jobs();
        jobs.iter()
            .filter(|job| job.job == name)
            .cloned()
            .collect::<Vec<_>>()
    };
    let until = Instant::now() + Duration::from_secs(20);
    while Instant::now() < until && jobs("good").first().is_none_or(|job| job.runs() < 2) {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(jobs("good")[0].runs() >= 2);
    assert_eq!(jobs("loop").len(), 2);
    assert!(jobs("off").is_empty());
    assert_eq!(recorder.host_variable("good"), Some(1.0));
    assert_eq!(RUNS.load(Relaxed), 1);

    // The loops sleep far longer than the stop waits for them, so none may be left to sleep. And it returns when they
    // ended, not when its patience is over. Both limits are wide: a busy host must not decide
    let start = Instant::now();
    assert_eq!(running.stop(Duration::from_secs(60)), Vec::<String>::new());
    assert!(start.elapsed() < Duration::from_secs(30));
}

#[test]
fn one_switch_for_all() {
    static STARTED: AtomicUsize = AtomicUsize::new(0);
    let modules = [
        module(
            "of all",
            Start::Module(|_| {
                STARTED.fetch_add(1, Relaxed);
                Err(Failure::Skip("a test".into()))
            }),
        ),
        ModuleDef {
            master_switch: None,
            switch_section: "plugins",
            thread: "other",
            ..module(
                "other",
                Start::Loop(|_| {
                    Ok(Box::new(|worker| {
                        worker.stop.sleep(Duration::from_secs(100));
                    }))
                }),
            )
        },
    ];
    let options = MemoryOptions::new([("plugins", "all", "no")]);
    let setup = Setup::bare(options, "".into(), 1);
    let running = start(&modules, &setup, Recorder::new());
    let until = Instant::now() + Duration::from_secs(20);
    while Instant::now() < until && running.jobs().is_empty() {
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(running.jobs().iter().any(|job| job.job == "other"));
    assert!(running.stop(Duration::from_secs(10)).is_empty());
    assert_eq!(STARTED.load(Relaxed), 0);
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

#[cfg(unix)]
mod unix {
    use std::{
        fs,
        process::Command,
        time::{Duration, Instant},
    };

    use nd_collect_framework::{Helper, Line, Stop};

    fn shell(script: &str) -> Command {
        let mut command = Command::new("sh");
        command.args(["-c", script]);
        command
    }

    #[test]
    fn helpers() {
        let stop = Stop::default();
        let mut helper = Helper::spawn(shell("echo one; printf two; exit 3"), &stop).unwrap();
        assert_eq!(helper.line(None).unwrap(), Line::Is("one"));
        assert_eq!(helper.line(None).unwrap(), Line::Is("two"));
        assert_eq!(helper.line(None).unwrap(), Line::End);
        let status = helper.finish(Duration::from_secs(10)).unwrap();
        assert_eq!(status.unwrap().code(), Some(3));

        let long = "head -c 20000 /dev/zero | tr '\\0' x";
        let mut helper = Helper::spawn(shell(long), &stop).unwrap();
        let mut size = 0;
        while let Line::Is(piece) = helper.line(None).unwrap() {
            size += piece.len();
        }
        assert_eq!(size, 20000);

        // what the shell started ends with it
        let mut helper = Helper::spawn(shell("sleep 1000 & echo $!; wait"), &stop).unwrap();
        let Line::Is(pid) = helper.line(None).unwrap() else {
            panic!("no line");
        };
        let sleeper = format!("/proc/{pid}/stat");
        let soon = Some(Instant::now() + Duration::from_millis(30));
        assert_eq!(helper.line(soon).unwrap(), Line::TimedOut);
        std::thread::scope(|scope| {
            scope.spawn(|| {
                std::thread::sleep(Duration::from_millis(30));
                stop.set();
            });
            assert_eq!(helper.line(None).unwrap(), Line::Stopped);
        });
        drop(helper);
        let is_there = || {
            // a zombie waits for its new parent
            fs::read_to_string(&sleeper).is_ok_and(|stat| !stat.contains(") Z "))
        };
        let until = Instant::now() + Duration::from_secs(5);
        while is_there() && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(!is_there());
    }
}
