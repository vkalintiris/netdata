// SPDX-License-Identifier: GPL-3.0-or-later
//! `perf.plugin`: what the counting units of the processors and the kernel count, summed over all processors.
//!
//! Counting every process needs the capability `CAP_PERFMON`, which the program gets from its file.
//!
//! The way of a sample: [`sampler`] holds a counter for each selected event of [`events`] on each processor of [`cpus`],
//! grouped so that related ones count at the same time. At each tick it reads them, extrapolates those that had to take
//! turns, and sums; [`collector`] gives the sums to the tables of [`charts`]. The counters are opened through [`kernel`],
//! which [`syscall`] implements and tests fake. Everything else is `nd-plugin`.

mod args;
mod charts;
mod collector;
mod cpus;
mod events;
#[cfg(test)]
mod fake;
mod kernel;
mod sampler;
mod syscall;

use std::collections::BTreeSet;

use nd_plugin::{About, End, FOUR_HOURS, Unknown, run};
use nix::sys::resource::{Resource, getrlimit, setrlimit};

const ABOUT: About = About {
    name: "perf.plugin",
    summary: "Performance counters of the processors",
    options: args::OPTIONS,
    unknown: Unknown::Ignore,
    restart_after: Some(FOUR_HOURS),
    ..About::DEFAULT
};

fn main() {
    run(&ABOUT, |mut plugin| {
        let mut events = BTreeSet::new();
        plugin.arguments(|word, _| Ok(args::select(word, &mut events)))?;
        if events.is_empty() {
            return Err(End::disable("no charts enabled - nothing to do"));
        }
        allow_open_files();
        plugin.collect(&[collector::MODULE], events)
    })
}

/// There is an open file for each counter of each processor, which on large machines is more than the usual limit.
fn allow_open_files() {
    let raised = getrlimit(Resource::RLIMIT_NOFILE)
        .and_then(|(_, hard)| setrlimit(Resource::RLIMIT_NOFILE, hard, hard));
    if let Err(error) = raised {
        tracing::warn!("cannot raise the limit of open files: {error}");
    }
}
