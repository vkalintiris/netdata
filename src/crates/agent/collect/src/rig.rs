// SPDX-License-Identifier: GPL-3.0-or-later
use std::{path::Path, sync::Arc, time::Duration};

use crate::{Cx, Failure, MemoryOptions, Module, ModuleDef, Recorder, Setup, Start, Tick};

/// Runs one module by hand in a test, with a clock of its own and files under a directory that stands for the host.
pub struct Rig {
    pub setup: Arc<Setup>,
    pub options: Arc<MemoryOptions>,
    pub recorder: Arc<Recorder>,
    pub tick: Tick,
    module: Box<dyn Module>,
}

impl Rig {
    /// `options` are `(section, name, value)`.
    pub fn start<'a>(
        module: &ModuleDef,
        host: &Path,
        options: impl IntoIterator<Item = (&'a str, &'a str, &'a str)>,
    ) -> Result<Self, Failure> {
        let options = MemoryOptions::new(options);
        let setup = Setup::with_lxc(options.clone(), host.into(), 1, false);
        let Start::Module(start) = module.start else {
            return Err(Failure::disable("a module with a loop of its own"));
        };
        Ok(Self {
            module: start(&setup.env(module))?,
            setup,
            options,
            recorder: Recorder::new(),
            tick: Tick {
                now: 1_700_000_000_000_000,
                uptime: Duration::from_secs(1000),
                elapsed: Duration::ZERO,
                update_every: 1,
            },
        })
    }

    /// Collects now.
    pub fn collect(&mut self) -> Result<(), Failure> {
        let cx = Cx {
            sink: &*self.recorder,
            tick: self.tick,
        };
        self.module.collect(&cx)
    }
    /// Lets time pass, and collects.
    pub fn after(&mut self, seconds: u64) -> Result<(), Failure> {
        self.tick.elapsed = Duration::from_secs(seconds);
        self.tick.uptime += self.tick.elapsed;
        self.tick.now += seconds * 1_000_000;
        self.collect()
    }
}
