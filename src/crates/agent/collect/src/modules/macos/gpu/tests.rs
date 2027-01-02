// SPDX-License-Identifier: GPL-3.0-or-later
use std::{cell::RefCell, collections::VecDeque, path::Path, rc::Rc};

use super::*;
use crate::Rig;

/// From an M2: the first pair is the state without a clock.
const TABLE: &str = "000000007d00000000e7761a6c02000000617a2499020000001a2930bc0200000082b239f80200008041294207030000\
                     00ddab495c0300008042c04f8403000080c95353a7030000";

fn m2() -> Vec<f64> {
    let digits = TABLE.as_bytes().chunks(2);
    let byte = |pair: &[u8]| u8::from_str_radix(str::from_utf8(pair).unwrap(), 16).unwrap();
    clocks(&digits.map(byte).collect::<Vec<u8>>())
}

/// `OFF` and the first of fifteen states, as an M2 has them.
fn states(off: i64, busy: &[i64]) -> Channel {
    let mut states = vec![("OFF".to_owned(), off)];
    let time = |at: usize| busy.get(at).copied().unwrap_or_default();
    states.extend((0..15).map(|at| (format!("P{}", at + 1), time(at))));
    Channel {
        name: STATES,
        unit: "24Mticks".into(),
        data: Data::States(states),
    }
}

fn energy(name: &'static str, unit: &str, value: i64) -> Channel {
    Channel {
        name,
        unit: unit.into(),
        data: Data::Number(value),
    }
}

#[derive(Default)]
struct Mac {
    /// Nothing more is an error.
    counted: VecDeque<Option<(u64, Vec<Channel>)>>,
    named: Vec<f64>,
    smc: Option<Vec<f64>>,
}

struct Made(Rc<RefCell<Mac>>);

impl Source for Made {
    fn counted(&mut self, _: &Tick) -> io::Result<Option<(Duration, Vec<Channel>)>> {
        let next = self.0.borrow_mut().counted.pop_front();
        let next = next.ok_or_else(|| io::Error::other("nothing"))?;
        Ok(next.map(|(seconds, channels)| (Duration::from_secs(seconds), channels)))
    }
    fn named_temperatures(&mut self, _: &Tick) -> Vec<f64> {
        self.0.borrow().named.clone()
    }
    fn smc_temperatures(&mut self, _: &Tick) -> Option<Vec<f64>> {
        self.0.borrow().smc.clone()
    }
}

fn rig(mac: Mac) -> (Rig, Rc<RefCell<Mac>>) {
    let mac = Rc::new(RefCell::new(mac));
    let source = Made(mac.clone());
    let rig = Rig::start_with(&MODULE, Path::new(""), [], |env| {
        Ok(Box::new(Gpu::new(env, source, m2(), 10)))
    });
    (rig.unwrap(), mac)
}

fn value(rig: &Rig, chart: &str, dimension: &str) -> Option<i64> {
    rig.recorder.chart(chart)?.value(dimension)
}

#[test]
fn the_clocks_of_an_m2() {
    let expected = [444.0, 612.0, 808.0, 968.0, 1110.0, 1236.0, 1338.0, 1398.0];
    assert_eq!(m2(), expected);
    assert!(clocks(&[1, 2, 3]).is_empty() && clocks(&[0; 8]).is_empty());
}

#[test]
fn states_become_usage() {
    let Data::States(quarter) = states(75, &[20, 0, 5]).data else {
        panic!();
    };
    let found = usage(&quarter, &[400.0, 600.0, 800.0]).unwrap();
    assert_eq!(found.utilization, 25.0);
    assert_eq!(found.shares, [80.0, 0.0, 20.0]);
    assert_eq!(found.megahertz, 480.0);

    let Data::States(idle) = states(100, &[]).data else {
        panic!();
    };
    let found = usage(&idle, &[400.0]).unwrap();
    assert_eq!((found.utilization, found.megahertz), (0.0, 0.0));
    // fewer states than clocks, no time at all, and no state that is busy
    assert_eq!(usage(&idle, &[1.0; 16]), None);
    assert_eq!(usage(&[("P1".into(), 0)], &[1.0]), None);
    assert_eq!(usage(&[("Idle 2".into(), 5)], &[1.0]), None);
}

#[test]
fn the_energy_of_the_better_channel_counts() {
    let two = Duration::from_secs(2);
    let coarse = energy("GPU", "mJ", 9000);
    let fine = energy("GPU Energy", "nJ", 3_000_000_000);
    assert_eq!(power_of(&[coarse.clone(), fine], two), Some(1.5));
    let strange = energy("GPU Energy", "kWh", 3);
    assert_eq!(power_of(&[strange, coarse], two), Some(4.5));
    assert_eq!(power_of(&[energy("GPU", "mJ", -1)], two), None);
}

#[test]
fn charts_of_a_second() {
    let second = vec![
        states(75, &[20, 0, 5]),
        energy("GPU Energy", "nJ", 1_500_000_000),
    ];
    let (mut rig, _) = rig(Mac {
        counted: [None, Some((1, second.clone())), Some((3600, second))].into(),
        smc: Some(vec![70.0, 71.0]),
        ..Mac::default()
    });
    rig.collect().unwrap();
    assert!(rig.recorder.chart("macos.gpu_utilization").is_none());
    let temperature = rig.recorder.chart("macos.gpu_temperature").unwrap();
    assert_eq!(temperature.value("temperature"), Some(70_500));
    assert_eq!(temperature.update_every, 10);
    assert_eq!(temperature.label("source"), Some("smc"));

    rig.after(1).unwrap();
    assert_eq!(
        value(&rig, "macos.gpu_utilization", "utilization"),
        Some(25_000)
    );
    assert_eq!(
        value(&rig, "macos.gpu_power_draw", "power_draw"),
        Some(1500)
    );
    let states = rig
        .recorder
        .chart("macos.gpu_performance_state_residency")
        .unwrap();
    assert_eq!(states.dimensions.len(), 8);
    assert_eq!(states.value("pstate_0_444mhz"), Some(80_000));
    assert_eq!(states.value("pstate_2_808mhz"), Some(20_000));
    assert_eq!(
        value(&rig, "macos.gpu_clock_freq", "frequency"),
        Some(516_800)
    );
    let updates = |rig: &Rig| rig.recorder.chart("macos.gpu_power_draw").unwrap().updates;
    let before = updates(&rig);
    // the Mac slept
    rig.after(1).unwrap();
    assert_eq!(updates(&rig), before);
}

#[test]
fn charts_end_when_their_source_does_and_come_back() {
    let second = || Some((1, vec![states(75, &[25]), energy("GPU", "mJ", 1500)]));
    let (mut rig, mac) = rig(Mac {
        counted: [None, second()].into(),
        named: vec![50.0],
        ..Mac::default()
    });
    rig.collect().unwrap();
    rig.after(1).unwrap();
    assert_eq!(rig.recorder.live().len(), 5);
    let graphics = |rig: &Rig| {
        let graphics = &rig.setup.shared.graphics;
        (graphics.has_temperature(), graphics.has_power())
    };
    mac.borrow_mut().named.clear();
    assert!(rig.after(1).is_err() && rig.after(1).is_err());
    assert_eq!(rig.recorder.live().len(), 5);
    assert_eq!(graphics(&rig), (true, true));
    assert!(rig.after(1).is_err());
    assert!(rig.recorder.live().is_empty());
    assert_eq!(graphics(&rig), (false, false));

    mac.borrow_mut().smc = Some(vec![60.0]);
    mac.borrow_mut().counted = [None, second()].into();
    rig.after(10).unwrap();
    rig.after(1).unwrap();
    assert_eq!(rig.recorder.live().len(), 5);
    assert_eq!(graphics(&rig), (true, true));
    let temperature = rig.recorder.chart("macos.gpu_temperature").unwrap();
    assert_eq!(temperature.label("source"), Some("smc"));
}

#[test]
fn graphics_without_power_have_a_gap() {
    let (mut rig, mac) = rig(Mac {
        smc: Some(vec![60.0]),
        ..Mac::default()
    });
    let _ = rig.collect();
    let updates = |rig: &Rig| rig.recorder.chart("macos.gpu_temperature").unwrap().updates;
    let before = updates(&rig);
    mac.borrow_mut().smc = Some(Vec::new());
    for _ in 0..5 {
        let _ = rig.after(10);
    }
    assert_eq!(updates(&rig), before);
    assert_eq!(rig.recorder.live(), ["macos.gpu_temperature"]);
    assert!(rig.setup.shared.graphics.has_temperature());
    mac.borrow_mut().smc = Some(vec![61.0]);
    let _ = rig.after(10);
    assert_eq!(
        value(&rig, "macos.gpu_temperature", "temperature"),
        Some(61_000)
    );
}

/// Elsewhere, as on a virtual machine, it says why not.
#[test]
fn this_mac_answers() {
    match Rig::start(&MODULE, Path::new(""), []) {
        Ok(mut rig) => {
            rig.collect().unwrap();
            // the counters of the GPU need time to move between two samples
            std::thread::sleep(Duration::from_millis(200));
            rig.after(1).unwrap();
            assert!(rig.recorder.chart("macos.gpu_utilization").is_some());
        }
        Err(why) => assert!(!nd_sys::macos::smc::Smc::exists(), "{why}"),
    }
}
