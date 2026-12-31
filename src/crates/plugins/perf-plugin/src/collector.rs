// SPDX-License-Identifier: GPL-3.0-or-later
//! The one module of the plugin: it opens the selected counters and fills the charts from them.

use std::collections::BTreeSet;
use std::io;
use std::path::PathBuf;

use nd_plugin::{Charts, Cx, Env, Failure, Instance, Module, ModuleDef, Start};

use crate::charts::{CHARTS, Counts};
use crate::cpus;
use crate::events::Event;
use crate::kernel::Kernel;
use crate::sampler::{Refusal, Sampler, Trouble};
use crate::syscall::Linux;

/// The modules share the selected events.
pub const MODULE: ModuleDef<BTreeSet<Event>> = ModuleDef {
    module: "",
    ..ModuleDef::new("perf.plugin", "perf", Start::Module(start))
};

/// What is logged only the first time, however often the counters are opened.
#[derive(Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Once {
    Refused(Event),
    SkippedSomewhere(Event),
    /// By the first event of the group, which is the same on all processors.
    Unscheduled(Event),
}

struct Perf<K: Kernel> {
    kernel: K,
    selected: BTreeSet<Event>,
    online_file: PathBuf,
    /// The processors that the counters are open on.
    cpus: Vec<u32>,
    sampler: Sampler<K::Counter>,
    counts: Counts,
    charts: Charts<Counts>,
    logged: BTreeSet<Once>,
}

fn start(env: &Env<BTreeSet<Event>>) -> Result<Box<dyn Module>, Failure> {
    let online_file = env.host_path(cpus::ONLINE_FILE);
    Ok(Box::new(Perf::open(env, Linux, online_file)?))
}

/// What the user can do about an error of opening a counter.
fn hint(error: &io::Error) -> &'static str {
    match error.raw_os_error() {
        Some(libc::EACCES | libc::EPERM) => " (the program needs the capability CAP_PERFMON)",
        Some(libc::EBUSY) => " (another user has the counting unit for itself)",
        Some(libc::EMFILE | libc::ENFILE) => {
            " (each counter of each processor is an open file: raise the limit of open files of the service, \
             LimitNOFILE, or select fewer charts)"
        }
        _ => "",
    }
}

impl<K: Kernel> Perf<K> {
    fn open(env: &Env<BTreeSet<Event>>, kernel: K, online_file: PathBuf) -> Result<Self, Failure> {
        let mut perf = Self {
            kernel,
            selected: env.setup.shared.clone(),
            cpus: cpus::online(&online_file),
            online_file,
            sampler: Sampler::default(),
            counts: Counts {
                open: BTreeSet::new(),
                counted: Default::default(),
                seconds: i32::try_from(env.setup.update_every).unwrap_or(i32::MAX),
            },
            charts: env.table(&CHARTS).charts(Instance::default()),
            logged: BTreeSet::new(),
        };
        perf.open_counters();

        if perf.counts.open.is_empty() {
            return Err(Failure::disable("all perf counters are disabled"));
        }
        Ok(perf)
    }

    fn first(&mut self, what: Once) -> bool {
        self.logged.insert(what)
    }

    fn open_counters(&mut self) {
        // Closed before the new ones open, so that they do not compete for the counting units.
        self.sampler = Sampler::default();
        let (sampler, refusals) = Sampler::open(&mut self.kernel, &self.selected, &self.cpus);
        self.sampler = sampler;
        self.counts.open = self.sampler.events();

        for refusal in refusals {
            let Refusal {
                event,
                cpu,
                error,
                elsewhere,
            } = refusal;
            if elsewhere && self.first(Once::SkippedSomewhere(event)) {
                tracing::warn!(
                    "{event:?} is not counted on processor {cpu}, which is offline or cannot count it: {error}"
                );
            } else if !elsewhere && self.first(Once::Refused(event)) {
                tracing::error!(
                    "not collecting {event:?}: processor {cpu} refused it: {error}{}",
                    hint(&error)
                );
            }
        }
        tracing::debug!(
            "counting {:?} on the processors {:?}",
            self.counts.open,
            self.cpus
        );
    }

    /// Opens the counters anew when processors came or went: their counters are dead, or missing.
    fn follow_processors(&mut self) {
        if let Some(online) = cpus::listed(&self.online_file)
            && online != self.cpus
        {
            tracing::info!("the processors that are online changed, opening the counters again");
            self.cpus = online;
            self.open_counters();
        }
    }

    fn report(&mut self, trouble: Trouble) {
        match trouble {
            Trouble::Read { event, cpu, error } => {
                tracing::error!("cannot read {event:?} of processor {cpu}: {error}");
            }
            Trouble::Restart { cpu, error } => {
                tracing::error!("cannot restart a group of processor {cpu}: {error}");
            }
            Trouble::Unscheduled { cpu, events } => {
                if let Some(&leader) = events.first()
                    && self.first(Once::Unscheduled(leader))
                {
                    tracing::error!(
                        "no values for {events:?}: processor {cpu} never counted them together. The NMI watchdog \
                         holds one of its counters: 'sysctl kernel.nmi_watchdog=0' frees it. Else select fewer charts."
                    );
                }
            }
        }
    }
}

impl<K: Kernel> Module for Perf<K>
where
    K::Counter: 'static,
{
    fn collect(&mut self, cx: &Cx<'_>) -> Result<(), Failure> {
        // The first collection after this is a baseline again, so no sum mixes the two sets of processors.
        self.follow_processors();

        let sample = self.sampler.collect();
        for trouble in sample.troubles {
            self.report(trouble);
        }
        tracing::debug!("counted {:?}", sample.counts);

        self.counts.counted = sample.counts;
        self.charts.update(cx, &self.counts);
        Ok(())
    }
}

#[cfg(test)]
mod tests;
