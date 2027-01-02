// SPDX-License-Identifier: GPL-3.0-or-later
//! Scripts that hang and fail, and restarts, at random.

use nd_test::Random;
use std::{collections::BTreeMap, path::Path, sync::Arc};

use nd_base::lock;
use nd_model::Chart;

use crate::tests::{
    daemon::{Daemon, RAISED, directory, fail, hang},
    harness::Setup,
};

/// What people know of one alert.
#[derive(Default)]
struct Known {
    /// The number of the event, and the status.
    last: Option<(u32, String)>,
    /// The daemon has started again since, and tells once more what is raised.
    is_new_start: bool,
    /// The daemon ended while the last script ran.
    is_cut_off: bool,
}

impl Known {
    fn hear(&mut self, event: u32, status: &str) {
        if let Some((before, last)) = &self.last {
            assert!(event > *before, "{status} {event} after {last} {before}");
            let is_clear = status == "CLEAR";
            let may_be_again = if is_clear {
                self.is_cut_off
            } else {
                self.is_new_start
            };
            assert!(last != status || may_be_again, "{status} twice");
        } else {
            assert_ne!(status, "CLEAR", "of nothing");
        }
        *self = Self {
            last: Some((event, status.to_owned())),
            ..Self::default()
        };
    }
}

const PLACES: usize = 4;

struct Game {
    daemon: Daemon,
    charts: Vec<Arc<Chart>>,
    values: Vec<i64>,
    known: BTreeMap<String, Known>,
    /// The alert of each script of this daemon.
    started: Vec<String>,
}

impl Game {
    fn second(&mut self) {
        let stage = &self.daemon.stage;
        stage.clock.pass(1);
        for (chart, value) in self.charts.iter().zip(&self.values) {
            stage.collect(chart, &[("value", *value)]);
        }
        self.daemon.round();
        self.check();
    }

    fn check(&mut self) {
        let stage = &self.daemon.stage;
        for line in stage.scripts.take() {
            let known = self.known.entry(line[8].clone()).or_default();
            known.hear(line[5].parse().unwrap(), &line[9]);
            self.started.push(line[8].clone());
        }
        assert!(lock(&stage.scripts.running).len() <= PLACES);
        let (waiting, is_right) = stage.health.waiting_messages();
        assert!(is_right);
        assert!(waiting.iter().all(|count| *count <= 2), "{waiting:?}");
    }

    fn restart(mut self, directory: &Path, is_killed: bool) -> Self {
        // of the others a daemon that is not killed sees the end
        let mut cut_off = lock(&self.daemon.stage.scripts.running).clone();
        cut_off.retain(|_, hangs| is_killed || *hangs);
        if !is_killed {
            self.daemon.stage.health.stop();
            self.daemon.stage.health.run();
            self.check();
        }
        let clock = self.daemon.stage.clock.clone();
        let database = self.daemon.stage.database.clone();
        for number in cut_off.into_keys() {
            // it is the last one of its alert: none can follow it while it runs
            self.known
                .get_mut(&self.started[number])
                .unwrap()
                .is_cut_off = true;
        }
        for known in self.known.values_mut() {
            known.is_new_start = true;
        }
        drop(self.daemon);
        clock.pass(3);
        let daemon = Daemon::new(Setup {
            clock,
            database,
            scripts_at_once: PLACES,
            ..Setup::new(directory)
        });
        let charts = daemon.charts(self.charts.len());
        Self {
            daemon,
            charts,
            values: self.values,
            known: self.known,
            started: Vec::new(),
        }
    }
}

fn play(seed: u64) {
    let mut random = Random::new(seed);
    let directory = directory(RAISED);
    let daemon = Daemon::new(Setup {
        scripts_at_once: PLACES,
        ..Setup::new(directory.path())
    });
    let charts = daemon.charts(5);
    let mut game = Game {
        values: vec![1; charts.len()],
        charts,
        daemon,
        known: BTreeMap::new(),
        started: Vec::new(),
    };
    for _ in 0..300 {
        match random.of(0..30) {
            0..19 => {
                let chart = random.of(0..5) as usize;
                game.values[chart] = [1, 15, 25][random.of(0..3) as usize];
            }
            19..23 => hang(&game.daemon, random.of(0..2) == 0),
            23 => {
                // shorter than the attempts for one message
                fail(&game.daemon, true);
                for _ in 0..random.of(0..8) {
                    game.second();
                }
                fail(&game.daemon, false);
            }
            24 => (0..random.of(0..40)).for_each(|_| game.second()),
            25 => game = game.restart(directory.path(), random.of(0..8) != 0),
            _ => {}
        }
        for _ in 0..random.of(0..3) {
            game.second();
        }
    }
    hang(&game.daemon, false);
    (0..100).for_each(|_| game.second());
    for (chart, value) in game.charts.iter().zip(&game.values) {
        let known = game.known.get(&*chart.id).and_then(|of| of.last.as_ref());
        let status = known.map(|(_, status)| &**status);
        match value {
            1 => assert!(matches!(status, None | Some("CLEAR")), "{status:?}"),
            15 => assert_eq!(status, Some("WARNING")),
            _ => assert_eq!(status, Some("CRITICAL")),
        }
    }
    assert_eq!(game.daemon.stage.health.waiting_messages().0, [0; 0]);
}

/// Whatever happens, people hear the last status of each alert, in the order of its events, and nothing twice.
#[test]
fn people_know_the_last_status_in_the_end() {
    std::thread::scope(|scope| {
        for seed in 1..=6 {
            std::thread::Builder::new()
                .name(format!("seed {seed}"))
                .spawn_scoped(scope, move || play(seed))
                .unwrap();
        }
    });
}
