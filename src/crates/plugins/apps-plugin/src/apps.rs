// SPDX-License-Identifier: GPL-3.0-or-later
//! All that is known, brought up to date once for each interval. Charts, Functions and other plugins read it.

use std::io;

use crate::{
    assign::Families,
    counters::{Counters, Cpu},
    ebpf::{Available, Ebpf},
    files::OpenFiles,
    groups::Groups,
    names::Names,
    normalize::{Processors, Shares, shares},
    options::{Files, Settings},
    proportion::Sampler,
    scan::{Scanner, now},
    system::System,
    targets::Limits,
};

/// When more different files than this are open, the processes with the most of them are left out, unless the user wants
/// all.
const FILES_MAX: usize = 100_000;

pub struct Apps<S> {
    pub system: S,
    groups: Groups,
    pub settings: Settings,
    /// Seconds between two updates.
    pub update_every: u32,
    pub scanner: Scanner,
    pub families: Families,
    names: Names,
    processors: Processors,
    /// For the processor time in charts.
    pub shares: Shares,
    sampler: Option<Sampler>,
    ebpf: Ebpf,
    /// What the eBPF plugin gave in this update.
    pub kernel_counts: Available,
}

impl<S: System> Apps<S> {
    pub fn new(
        mut system: S,
        groups: Groups,
        names: Names,
        settings: Settings,
        update_every: u32,
    ) -> Self {
        let follow = settings.files != Files::No;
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
        Self {
            families: Families::new(&groups, limits, settings.users, settings.user_groups),
            scanner: Scanner::new(files),
            system,
            groups,
            settings,
            update_every,
            names,
            processors: Processors::default(),
            shares: Shares::default(),
            sampler: sample.then(|| Sampler::new(settings.proportional, update_every)),
            ebpf: Ebpf::new(),
            kernel_counts: Available::default(),
        }
    }

    pub fn has_proportional_memory(&self) -> bool {
        self.sampler.is_some()
    }

    pub fn update(&mut self) -> io::Result<()> {
        self.scanner.scan(&mut self.system, &self.groups)?;
        let number = self.scanner.number;
        let Scanner { table, files, .. } = &mut self.scanner;
        if let Some(sampler) = &mut self.sampler {
            sampler.sample(&mut self.system, table, number);
        }
        self.families
            .update(table, files, &self.groups, &mut self.names, now());
        let apps = &mut self.families.apps.targets;
        self.kernel_counts = self.ebpf.update(table, apps, now);

        let mut all = Counters::default();
        for process in table.iter() {
            all = all.plus(process.rates);
        }
        // read last, so that it has at least what the processes have
        let ticks = self.system.cpu().unwrap_or_else(|error| {
            tracing::debug!("cannot read the processor time of the system: {error}");
            Cpu::default()
        });
        let (hz, processors) = (self.system.ticks(), self.system.processors());
        self.shares = shares(self.processors.rate(ticks, now(), hz, processors), &all);
        Ok(())
    }

    pub fn total_memory(&mut self) -> u64 {
        self.system.total_memory()
    }
}
