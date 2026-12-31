// SPDX-License-Identifier: GPL-3.0-or-later
//! The rows of a module for its Function go when the module ends, and only those.

use std::{
    sync::Arc,
    time::{Duration, Instant},
};

use crate::{
    Body, Cx, Env, Failure, MemoryOptions, Module, ModuleDef, Reading, Recorder, Running, Setup,
    Shared, Start, modules,
    modules::{cgroups, diskspace, diskstats},
    network_interfaces::Row,
    start,
};

/// A row for each Function of the collectors.
fn publish(env: &Env) {
    let shared = &env.setup.shared;
    shared.network_interfaces.publish(&mut vec![Row {
        name: "eth0".into(),
        is_virtual: false,
        in_container: false,
        carrier_up: true,
        operstate: "up",
        duplex: "full",
        speed: None,
        mtu: None,
        traffic: Arc::default(),
    }]);
    shared.block_devices.put(
        "sda",
        diskstats::Source {
            device: "sda".into(),
            kind: "physical",
            id: None,
            model: None,
            serial: None,
            readings: std::array::from_fn(|_| Reading::NONE),
        },
    );
    shared.mount_points.put(
        "/",
        diskspace::Source {
            mount_point: "/".into(),
            filesystem: "ext4".into(),
            root: "/".into(),
            readings: std::array::from_fn(|_| Reading::NONE),
        },
    );
    shared.cgroup_rows.put("box", cgroups::Row::empty());
}

/// The modules that have rows, in the order of [`rows`].
const WITH_ROWS: [&str; 4] = ["/proc/net/dev", "/proc/diskstats", "diskspace", "cgroups"];

/// Which of them have a row.
fn rows(setup: &Setup) -> [bool; 4] {
    let shared = &setup.shared;
    let network = shared.network_interfaces.table("here", 1, 0);
    [
        String::from_utf8_lossy(&network).contains("eth0"),
        !shared.block_devices.rows().is_empty(),
        !shared.mount_points.rows().is_empty(),
        !shared.cgroup_rows.rows().is_empty(),
    ]
}

/// Publishes at its first tick and does at the second what `END` says.
struct Ends<const END: u8>(Env, bool);

impl<const END: u8> Module for Ends<END> {
    fn collect(&mut self, _: &Cx<'_>) -> Result<(), Failure> {
        if !std::mem::replace(&mut self.1, true) {
            publish(&self.0);
            return Ok(());
        }
        match END {
            0 => Ok(()),
            1 => Err(Failure::Disable("no more".into())),
            _ => panic!("a bug of the test"),
        }
    }
}

fn module<const END: u8>(env: &Env) -> Result<Box<dyn Module>, Failure> {
    Ok(Box::new(Ends::<END>(env.clone(), false)))
}

fn looping<const PANIC: bool>(env: &Env) -> Result<Body, Failure> {
    let env = env.clone();
    Ok(Box::new(move |_| {
        publish(&env);
        assert!(!PANIC, "a bug of the test");
    }))
}

fn definition(name: &str) -> &'static ModuleDef {
    modules::ALL.iter().find(|def| def.name == name).unwrap()
}

/// Runs the module `name` of the daemon until `done`, with a start of the test in place of its own. `start_it` gets what
/// takes the rows of the module away. Returns what has rows after the stop.
fn rows_after(
    name: &str,
    start_it: impl Fn(fn(&Shared)) -> Start,
    done: impl Fn(&Setup, &Running) -> bool,
) -> [bool; 4] {
    let setup = Setup::bare(MemoryOptions::new([]), "/nonexistent".into(), 1);
    let def = definition(name);
    let def = ModuleDef {
        start: start_it(def.start.on_end().unwrap()),
        enabled: true,
        ..*def
    };
    let running = start(&[def], &setup, Recorder::new());
    let until = Instant::now() + Duration::from_secs(30);
    while !done(&setup, &running) {
        assert!(Instant::now() < until, "{name} did not get there");
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(running.stop(Duration::from_secs(30)).is_empty());
    rows(&setup)
}

#[test]
fn each_module_takes_its_own_rows_away_when_it_ends() {
    let with_rows: Vec<&str> = modules::ALL
        .iter()
        .filter(|def| def.start.on_end().is_some())
        .map(|def| def.name)
        .collect();
    let mut expected = WITH_ROWS;
    expected.sort_unstable();
    let mut found = with_rows.clone();
    found.sort_unstable();
    assert_eq!(found, expected);

    std::thread::scope(|scope| {
        for name in with_rows {
            scope.spawn(move || {
                let others = WITH_ROWS.map(|other| other != name);
                let gone = |setup: &Setup, _: &Running| rows(setup) == others;
                let start_it = |on_end| Start::ModuleWithRows(module::<1>, on_end);
                assert_eq!(rows_after(name, start_it, gone), others, "{name}");
            });
        }
    });
}

#[test]
fn rows_go_however_a_module_ends_and_stay_at_the_stop() {
    const OTHERS: [bool; 4] = [false, true, true, true];
    let ran_twice = |_: &Setup, running: &Running| running.jobs().iter().any(|j| j.runs() >= 2);
    let gone = |setup: &Setup, _: &Running| rows(setup) == OTHERS;
    let name = WITH_ROWS[0];
    std::thread::scope(|scope| {
        scope.spawn(move || {
            let start_it = |on_end| Start::ModuleWithRows(module::<0>, on_end);
            assert_eq!(rows_after(name, start_it, ran_twice), [true; 4]);
        });
        type OfTest = fn(fn(&Shared)) -> Start;
        let ends: [OfTest; 3] = [
            |on_end| Start::ModuleWithRows(module::<2>, on_end),
            |on_end| Start::LoopWithRows(looping::<false>, on_end),
            |on_end| Start::LoopWithRows(looping::<true>, on_end),
        ];
        for start_it in ends {
            scope.spawn(move || assert_eq!(rows_after(name, start_it, gone), OTHERS));
        }
    });
}
