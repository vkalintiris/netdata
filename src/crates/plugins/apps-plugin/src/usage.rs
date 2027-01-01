// SPDX-License-Identifier: GPL-3.0-or-later
//! What the processes of a target use together.

use crate::{
    counters::{Counters, Memory},
    ebpf::Totals,
    files::{FileCounts, OpenFiles},
    process::Process,
    table::Table,
    targets::{TargetId, Targets},
};

#[derive(Clone, Debug, Default)]
pub struct Usage {
    pub processes: u64,
    pub threads: u64,
    pub rates: Counters,
    pub memory: Memory,
    /// Resident memory where what is shared counts in part. See [`crate::process::Proportion`].
    pub estimated: u64,
    /// Different files: one that two processes have open counts once.
    pub files: FileCounts,
    pub handles: u64,
    /// The process that is nearest to its limit of open files.
    pub files_limit_percent: f64,
    /// In seconds.
    pub uptime_min: u64,
    pub uptime_max: u64,
    pub uptime_sum: u64,
    /// The only one that is a total since we started, and is not made anew.
    pub ebpf: Totals,
}

impl Usage {
    fn begin(&mut self) {
        *self = Self {
            ebpf: std::mem::take(&mut self.ebpf),
            uptime_min: u64::MAX,
            ..Self::default()
        };
    }

    fn add(&mut self, process: &Process) {
        self.processes += 1;
        self.threads += process.threads;
        self.rates = self.rates.plus(process.rates);
        self.memory = self.memory.plus(process.memory);
        self.handles += process.handles;
        self.estimated += process.proportion.estimate(process.memory.resident);
        self.files_limit_percent = self.files_limit_percent.max(process.files_limit.percent);
        self.uptime_min = self.uptime_min.min(process.uptime);
        self.uptime_max = self.uptime_max.max(process.uptime);
        self.uptime_sum += process.uptime;
    }

    pub fn uptime_average(&self) -> u64 {
        self.uptime_sum / self.processes.max(1)
    }
}

/// Makes the usage of all targets of a family anew. `target_of` says where a process belongs.
pub fn sum_up(
    targets: &mut Targets,
    table: &Table,
    mut files: Option<&mut OpenFiles>,
    target_of: impl Fn(&Process) -> Option<TargetId>,
) {
    // only charts show the different files
    files = files.filter(|_| targets.with_charts);
    for target in targets.iter_mut() {
        target.usage.begin();
    }
    let mut members: Vec<(TargetId, &Process)> = Vec::with_capacity(table.len());
    members.extend(
        table
            .iter()
            .filter_map(|process| Some((target_of(process)?, process))),
    );
    // a file is marked with the last target that counted it, so the processes of a target come one after the other
    members.sort_unstable_by_key(|(id, _)| *id);
    for members in members.chunk_by(|(a, _), (b, _)| a == b) {
        let Some(target) = members.first().and_then(|(id, _)| targets.get_mut(*id)) else {
            continue;
        };
        for (_, process) in members {
            target.usage.add(process);
        }
        if let Some(files) = files.as_deref_mut() {
            files.begin_target();
            for (_, process) in members {
                files.count(&process.descriptors, &mut target.usage.files);
            }
        }
    }
    for target in targets
        .iter_mut()
        .filter(|target| target.usage.processes == 0)
    {
        target.usage.uptime_min = 0;
    }
}
