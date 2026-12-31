// SPDX-License-Identifier: GPL-3.0-or-later
//! The open counters, a group of each kind on every processor, and what they counted between two collections.

use std::collections::{BTreeMap, BTreeSet};
use std::io;

use crate::events::{Event, Group};
use crate::kernel::{Counter, Kernel, Reading};

/// A counter that ran for less than this part of the time it was wanted says too little to extrapolate from.
const LARGEST_SCALE: u64 = 100;

struct Member<C> {
    event: Event,
    counter: C,
    previous: Option<Reading>,
    failing: bool,
}

/// Counters that the kernel schedules together. The first member leads.
struct CounterGroup<C> {
    cpu: u32,
    group: Group,
    members: Vec<Member<C>>,
    /// Collections in which it had not yet run at all.
    never_ran: u32,
    restart_failing: bool,
}

/// After this many collections a group that never ran is not going to.
const NEVER_AFTER: u32 = 3;

/// A processor that refused an event.
#[derive(Debug)]
pub struct Refusal {
    pub event: Event,
    pub cpu: u32,
    pub error: io::Error,
    /// The event is still collected on the other processors.
    pub elsewhere: bool,
}

/// Something that went wrong while collecting.
#[derive(Debug)]
pub enum Trouble {
    /// Reported once, until the counter can be read again.
    Read {
        event: Event,
        cpu: u32,
        error: io::Error,
    },
    /// Reported once, until the group can be restarted again.
    Restart { cpu: u32, error: io::Error },
    /// The kernel accepted the group and never put it on the processor. Reported once.
    Unscheduled { cpu: u32, events: Vec<Event> },
}

#[derive(Debug, Default)]
pub struct Sample {
    /// Events counted since the previous collection, over all processors. An event is absent when the sum would not be
    /// that of all of them: at the first collection, and when a processor's counter cannot be read or did not run.
    pub counts: BTreeMap<Event, u64>,
    pub troubles: Vec<Trouble>,
}

/// The count between two reads, extrapolated to the whole time the counter was wanted.
fn scaled(previous: Reading, current: Reading) -> Option<u64> {
    let running = current.time_running.checked_sub(previous.time_running)?;
    let enabled = current.time_enabled.checked_sub(previous.time_enabled)?;
    let value = current.value.checked_sub(previous.value)?;
    if running == 0 || enabled / running >= LARGEST_SCALE {
        return None;
    }

    let scaled = u128::from(value) * u128::from(enabled) / u128::from(running);
    Some(u64::try_from(scaled).unwrap_or(u64::MAX))
}

/// Whether the counter was wanted for the whole interval and never got onto the processor.
fn starved(previous: Reading, current: Reading) -> bool {
    current.time_enabled > previous.time_enabled && current.time_running == previous.time_running
}

pub struct Sampler<C> {
    groups: Vec<CounterGroup<C>>,
}

impl<C> Default for Sampler<C> {
    /// Without any counter.
    fn default() -> Self {
        Sampler { groups: Vec::new() }
    }
}

impl<C: Counter> Sampler<C> {
    /// Opens every wanted event on every processor. An event that one processor refuses is left out altogether, as a sum
    /// over the others would pass for the sum of all. A processor that answers ENODEV is the exception: it went offline,
    /// or it cannot count this event at all.
    pub fn open<K: Kernel<Counter = C>>(
        kernel: &mut K,
        events: &BTreeSet<Event>,
        cpus: &[u32],
    ) -> (Self, Vec<Refusal>) {
        let mut wanted = events.clone();
        let mut refusals = Vec::new();

        // A refusal closes everything, and all begins anew without that event: closing only its counters would break up
        // the groups that they lead.
        loop {
            match Self::open_all(kernel, &wanted, cpus) {
                Ok((sampler, skipped)) => {
                    refusals.extend(skipped);
                    return (sampler, refusals);
                }
                Err(refusal) => {
                    wanted.remove(&refusal.event);
                    refusals.push(refusal);
                }
            }
        }
    }

    /// Processor by processor: opened event by event over all of them, an idle machine counted noticeably more cycles.
    fn open_all<K: Kernel<Counter = C>>(
        kernel: &mut K,
        events: &BTreeSet<Event>,
        cpus: &[u32],
    ) -> Result<(Self, Vec<Refusal>), Refusal> {
        let mut sampler = Self::default();
        let mut skipped = BTreeMap::new();

        for &cpu in cpus {
            let first_of_cpu = sampler.groups.len();
            for &event in events {
                let spec = event.spec();
                let mut joined = sampler
                    .groups
                    .iter()
                    .skip(first_of_cpu)
                    .position(|group| group.group == spec.group)
                    .map(|position| first_of_cpu + position);
                let leader = joined
                    .and_then(|index| sampler.groups.get(index))
                    .and_then(|group| group.members.first())
                    .map(|member| &member.counter);

                let mut result = kernel.open(spec, cpu, leader);
                // A group larger than the processor's counting unit is refused. Alone the counter takes turns with the
                // rest.
                if leader.is_some()
                    && matches!(&result, Err(e) if e.raw_os_error() == Some(libc::EINVAL))
                {
                    joined = None;
                    result = kernel.open(spec, cpu, None);
                }

                let counter = match result {
                    Ok(counter) => counter,
                    Err(error) => {
                        let elsewhere = error.raw_os_error() == Some(libc::ENODEV);
                        let refusal = Refusal {
                            event,
                            cpu,
                            error,
                            elsewhere,
                        };
                        if !elsewhere {
                            return Err(refusal);
                        }
                        skipped.insert(event, refusal);
                        continue;
                    }
                };

                let member = Member {
                    event,
                    counter,
                    previous: None,
                    failing: false,
                };
                match joined.and_then(|index| sampler.groups.get_mut(index)) {
                    Some(group) => group.members.push(member),
                    None => sampler.groups.push(CounterGroup {
                        cpu,
                        group: spec.group,
                        members: vec![member],
                        never_ran: 0,
                        restart_failing: false,
                    }),
                }
            }
        }

        let open = sampler.events();
        let skipped = skipped.into_values().map(|refusal| Refusal {
            elsewhere: open.contains(&refusal.event),
            ..refusal
        });
        Ok((sampler, skipped.collect()))
    }

    /// The events that are open.
    pub fn events(&self) -> BTreeSet<Event> {
        self.groups
            .iter()
            .flat_map(|group| group.members.iter().map(|member| member.event))
            .collect()
    }

    pub fn collect(&mut self) -> Sample {
        let mut sample = Sample::default();
        // Events of which a processor's count of this interval is unknown.
        let mut incomplete = BTreeSet::new();

        for group in &mut self.groups {
            let cpu = group.cpu;
            let mut restart = false;
            let mut ran = false;
            let mut wanted = false;

            for member in &mut group.members {
                let current = match member.counter.read() {
                    Ok(current) => current,
                    Err(error) => {
                        if !member.failing {
                            member.failing = true;
                            sample.troubles.push(Trouble::Read {
                                event: member.event,
                                cpu,
                                error,
                            });
                        }
                        member.previous = None;
                        incomplete.insert(member.event);
                        continue;
                    }
                };
                member.failing = false;
                ran |= current.time_running > 0;
                wanted |= current.time_enabled > 0;

                let Some(previous) = member.previous.replace(current) else {
                    incomplete.insert(member.event);
                    continue;
                };
                restart |= starved(previous, current);
                let Some(count) = scaled(previous, current) else {
                    incomplete.insert(member.event);
                    continue;
                };
                let total = sample.counts.entry(member.event).or_insert(0);
                *total = total.saturating_add(count);
            }

            if ran {
                group.never_ran = NEVER_AFTER;
            } else if wanted && group.never_ran < NEVER_AFTER {
                group.never_ran += 1;
                if group.never_ran == NEVER_AFTER {
                    let events = group.members.iter().map(|member| member.event).collect();
                    sample.troubles.push(Trouble::Unscheduled { cpu, events });
                }
            }

            // Some kernels leave a group off the processor for good.
            if restart && let Some(leader) = group.members.first() {
                match leader.counter.restart_group() {
                    Ok(()) => group.restart_failing = false,
                    Err(error) => {
                        if !group.restart_failing {
                            group.restart_failing = true;
                            sample.troubles.push(Trouble::Restart { cpu, error });
                        }
                    }
                }
            }
        }

        sample.counts.retain(|event, _| !incomplete.contains(event));
        sample
    }
}

#[cfg(test)]
mod tests;
