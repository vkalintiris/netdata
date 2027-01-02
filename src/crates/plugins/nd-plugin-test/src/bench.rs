// SPDX-License-Identifier: GPL-3.0-or-later
use std::{path::PathBuf, sync::Arc, time::Duration};

use nd_collect_framework::{Cx, Env, MemoryOptions, ModuleDef, Recorder, Setup, Sink, Tick};

/// What `module` gets when it starts, on a host without options. `shared` is what the modules of its program share.
pub fn env<X>(module: &ModuleDef<X>, update_every: u32, shared: X) -> Env<X> {
    let setup = Setup::new(
        MemoryOptions::new([]),
        PathBuf::new(),
        update_every,
        Arc::default(),
        shared,
        Arc::default(),
    );
    setup.env(module)
}

/// Runs a part of a plugin that fills charts, with a clock of its own, and records the charts.
///
/// For what the `Rig` cannot run: charts that a test fills without their module, or a module that the test has to reach into.
pub struct Bench<T> {
    pub part: T,
    pub recorder: Arc<Recorder>,
    sink: Arc<dyn Sink>,
    pub tick: Tick,
}

impl<T> Bench<T> {
    /// `part` was made with `env`.
    pub fn new<X>(env: &Env<X>, part: T) -> Self {
        let recorder = Recorder::new();
        Self {
            part,
            sink: recorder.clone(),
            recorder,
            tick: Tick {
                now: 1_700_000_000_000_000,
                uptime: Duration::from_secs(1000),
                elapsed: Duration::ZERO,
                update_every: env.setup.update_every,
            },
        }
    }

    /// The samples go to `sink` in place of the recorder. Before the first [`Bench::run`]: charts stay where they began.
    #[must_use]
    pub fn with_sink(self, sink: Arc<dyn Sink>) -> Self {
        Self { sink, ..self }
    }

    /// One tick, in which `work` does with the part what the plugin does.
    pub fn run<R>(&mut self, work: impl FnOnce(&mut T, &Cx<'_>) -> R) -> R {
        let cx = Cx {
            sink: &*self.sink,
            tick: self.tick,
        };
        let result = work(&mut self.part, &cx);
        self.sink.end_of_tick();
        result
    }

    /// Lets time pass up to the next tick.
    pub fn pass(&mut self, seconds: u64) {
        self.tick.elapsed = Duration::from_secs(seconds);
        self.tick.uptime += self.tick.elapsed;
        self.tick.now += seconds * 1_000_000;
    }
}
