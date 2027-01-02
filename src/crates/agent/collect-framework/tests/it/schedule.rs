// SPDX-License-Identifier: GPL-3.0-or-later
//! Which modules start, how often they run, and how they stop.

use std::{
    sync::atomic::{AtomicUsize, Ordering::Relaxed},
    time::{Duration, Instant},
};

use nd_collect_framework::{
    Cx, Every, Failure, MemoryOptions, Module, ModuleDef, Recorder, Setup, Start, Tick, start,
};

use crate::module;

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
    nd_test::wait_until("two runs of the good module", || {
        jobs("good").first().is_some_and(|job| job.runs() >= 2)
    });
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
    nd_test::wait_until("the module with no master switch", || {
        running.jobs().iter().any(|job| job.job == "other")
    });
    assert!(running.stop(Duration::from_secs(10)).is_empty());
    assert_eq!(STARTED.load(Relaxed), 0);
}
