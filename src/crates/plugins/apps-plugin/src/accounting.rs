// SPDX-License-Identifier: GPL-3.0-or-later
//! All that is known, brought up to date once for each interval. Charts, Functions and other plugins read it.

use std::io;

use crate::{
    assign::Families,
    counters::{Counters, Cpu},
    ebpf::{Available, Ebpf},
    files::OpenFiles,
    names::TargetNames,
    normalize::{Processors, Shares, shares},
    options::{Files, Settings},
    proportion::Sampler,
    scan::{Scanner, now},
    system::System,
    targets::Limits,
};
use app_groups::AppGroups;

/// When more different files than this are open, the processes with the most of them are left out, unless the user wants
/// all.
const FILES_MAX: usize = 100_000;

pub struct Accounting<S> {
    pub system: S,
    app_groups: AppGroups,
    pub settings: Settings,
    /// Seconds between two updates.
    pub update_every: u32,
    pub scanner: Scanner,
    pub families: Families,
    names: TargetNames,
    processors: Processors,
    /// For the processor time in charts.
    pub shares: Shares,
    sampler: Option<Sampler>,
    ebpf: Ebpf,
    /// What the eBPF plugin gave in this update.
    pub ebpf_available: Available,
}

impl<S: System> Accounting<S> {
    pub fn new(
        mut system: S,
        app_groups: AppGroups,
        names: TargetNames,
        settings: Settings,
        update_every: u32,
    ) -> Self {
        let follow = settings.files != Files::No && !S::KNOWN.handles;
        let mut files = follow.then(|| OpenFiles::new(settings.files_cache, update_every));
        if let Some(files) = &mut files
            && settings.files == Files::Auto
        {
            files.most = FILES_MAX;
        }
        let sample = settings.proportional > 0 && system.has_proportional_memory();
        if settings.proportional > 0 && !sample {
            tracing::warn!(
                "the kernel does not divide shared memory; the option '--pss' has no effect"
            );
        }
        let limits = Limits {
            targets: settings.max_targets,
            // one interval without a process proves nothing
            retire_after: u64::from(settings.retire_after.max(2 * update_every)) * 1_000_000,
        };
        let sampler = sample.then(|| Sampler::new(&system, settings.proportional, update_every));
        Self {
            families: Families::new(&app_groups, limits, S::KNOWN, &settings),
            scanner: Scanner::new(files),
            system,
            app_groups,
            settings,
            update_every,
            names,
            processors: Processors::default(),
            shares: Shares::default(),
            sampler,
            ebpf: Ebpf::new(),
            ebpf_available: Available::default(),
        }
    }

    pub fn has_proportional_memory(&self) -> bool {
        self.sampler.is_some()
    }

    pub fn update(&mut self) -> io::Result<()> {
        self.scanner.scan(&mut self.system, &self.app_groups)?;
        let number = self.scanner.number;
        let Scanner { table, files, .. } = &mut self.scanner;
        if let Some(sampler) = &mut self.sampler {
            sampler.sample(table, number);
        }
        self.families
            .update(table, files, &self.app_groups, &mut self.names, now());
        let apps = &mut self.families.apps.targets;
        self.ebpf_available = self.ebpf.update(table, apps);

        let mut all = Counters::default();
        for process in table.iter() {
            all = all.plus(process.rates);
        }
        // read last, so that it has at least what the processes have
        let time = self.system.cpu().unwrap_or_else(|error| {
            tracing::debug!("cannot read the processor time of the system: {error}");
            Some((Cpu::default(), 0))
        });
        self.shares = time.map_or(Shares::WHOLE, |(ticks, processors)| {
            let hz = self.system.ticks();
            shares(self.processors.rate(ticks, now(), hz, processors), &all)
        });
        Ok(())
    }

    pub fn total_memory(&mut self) -> u64 {
        self.system.total_memory()
    }
}
