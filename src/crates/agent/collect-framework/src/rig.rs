// SPDX-License-Identifier: GPL-3.0-or-later
use std::{path::Path, sync::Arc, time::Duration};

use crate::{Cx, Env, Failure, MemoryOptions, Module, ModuleDef, Recorder, Setup, Sink, Tick};

/// Runs one module by hand in a test, with a clock of its own and files under a directory that stands for the host.
pub struct Rig<X = ()> {
    pub setup: Arc<Setup<X>>,
    pub options: Arc<MemoryOptions>,
    pub recorder: Arc<Recorder>,
    sink: Arc<dyn Sink>,
    has_collected: bool,
    pub tick: Tick,
    module: Box<dyn Module>,
}

impl<X: Default + Send + Sync + 'static> Rig<X> {
    /// `options` are `(section, name, value)`.
    pub fn start<'a>(
        module: &ModuleDef<X>,
        host: &Path,
        options: impl IntoIterator<Item = (&'a str, &'a str, &'a str)>,
    ) -> Result<Self, Failure> {
        let Some(start) = module.start.module() else {
            return Err(Failure::disable("a module with a loop of its own"));
        };
        Self::start_with(module, host, options, start)
    }

    /// As [`Rig::start`], with another start than that of the entry: one that gives the module something made for the test in
    /// place of a device or a library.
    pub fn start_with<'a>(
        module: &ModuleDef<X>,
        host: &Path,
        options: impl IntoIterator<Item = (&'a str, &'a str, &'a str)>,
        start: impl FnOnce(&Env<X>) -> Result<Box<dyn Module>, Failure>,
    ) -> Result<Self, Failure> {
        let options = MemoryOptions::new(options);
        let setup = Setup::bare(options.clone(), host.into(), 1);
        let recorder = Recorder::new();
        Ok(Self {
            module: start(&setup.env(module))?,
            setup,
            options,
            sink: recorder.clone(),
            has_collected: false,
            recorder,
            tick: Tick {
                now: 1_700_000_000_000_000,
                uptime: Duration::from_secs(1000),
                elapsed: Duration::ZERO,
                update_every: 1,
            },
        })
    }
}

impl<X> Rig<X> {
    /// The samples go to `sink` in place of the recorder.
    ///
    /// Panics after the first collection: the charts that exist then would stay with the recorder.
    #[must_use]
    pub fn with_sink(self, sink: Arc<dyn Sink>) -> Self {
        assert!(!self.has_collected, "the sink comes too late");
        Self { sink, ..self }
    }
    /// Collects now.
    pub fn collect(&mut self) -> Result<(), Failure> {
        self.has_collected = true;
        let cx = Cx {
            sink: &*self.sink,
            tick: self.tick,
        };
        let result = self.module.collect(&cx);
        self.sink.end_of_tick();
        result
    }
    /// Lets time pass, and collects.
    pub fn after(&mut self, seconds: u64) -> Result<(), Failure> {
        self.tick.elapsed = Duration::from_secs(seconds);
        self.tick.uptime += self.tick.elapsed;
        self.tick.now += seconds * 1_000_000;
        self.collect()
    }

    /// Passes until this chart is there, for what a thread of the module finds: that runs when the machine lets it.
    pub fn pass_until_charted(&mut self, chart: &str) {
        let began = std::time::Instant::now();
        while self.recorder.chart(chart).is_none() {
            assert!(began.elapsed().as_secs() < 60, "no chart {chart}");
            std::thread::sleep(std::time::Duration::from_millis(5));
            self.after(1).unwrap();
        }
    }
}
