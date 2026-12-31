// SPDX-License-Identifier: GPL-3.0-or-later
//! The rules of the firewall `ipfw`: their counters, the states they made, and the memory of both.

use std::collections::{BTreeMap, BTreeSet};

use nd_base::Algorithm;
use nd_sys::freebsd::network::{Configuration, Ipfw};

use super::freebsd_module;
use crate::{
    ChartDef, Charts, Cx, DimensionSpec, DynChart, DynDim, Env, Failure, Instance, Module,
    ModuleDef, Start, Switch, Value, dim,
};

pub(super) const MODULE: ModuleDef = freebsd_module("ipfw", "ipfw", Start::Module(start));

#[derive(Clone, Copy)]
struct Memory {
    dynamic: u64,
    rules: u64,
}

static MEMORY: [ChartDef<Memory>; 1] = [ChartDef {
    type_id: "ipfw",
    id: "mem",
    family: "memory allocated",
    title: "Memory allocated by rules",
    units: "bytes",
    priority: 3005,
    switch: Switch::YesNo("allocated memory", true),
    dims: &[
        dim("dynamic").absolute(|m| m.dynamic.into()),
        dim("static").absolute(|m| m.rules.into()),
    ],
    ..ChartDef::STACKED
}];

const fn of_rules(
    id: &'static str,
    title: &'static str,
    units: &'static str,
    priority: i32,
) -> ChartDef<()> {
    let (family, option) = if priority < 3003 {
        ("static rules", "counters for static rules")
    } else {
        ("dynamic_rules", "number of dynamic rules")
    };
    ChartDef {
        type_id: "ipfw",
        id,
        family,
        title,
        units,
        priority,
        switch: Switch::YesNo(option, true),
        ..ChartDef::STACKED
    }
}

static PACKETS: ChartDef<()> = of_rules("packets", "Packets", "packets/s", 3001);
static BYTES: ChartDef<()> = of_rules("bytes", "Bytes", "bytes/s", 3002);
static ACTIVE: ChartDef<()> = of_rules("active", "Active rules", "rules", 3003);
static EXPIRED: ChartDef<()> = of_rules("expired", "Expired rules", "rules", 3004);

fn dimension(id: &str, algorithm: Algorithm, value: u64) -> DynDim<'_> {
    DynDim {
        spec: DimensionSpec {
            id,
            name: "",
            algorithm,
            multiplier: 1,
            divisor: 1,
            hidden: false,
        },
        value: Value::from(value),
    }
}

/// The active and expired states of each rule number.
fn states_of_rules(
    all: &Configuration,
    with_states: &mut BTreeSet<u32>,
) -> BTreeMap<u32, (u64, u64)> {
    let mut counts = BTreeMap::new();
    for state in &all.states {
        let (active, expired): &mut (u64, u64) = counts.entry(state.rule).or_default();
        if state.expired {
            *expired += 1;
        } else {
            *active += 1;
        }
    }
    // a rule that had states shows zero, until the rule is gone
    with_states.retain(|number| all.rules.iter().any(|rule| rule.number == *number));
    with_states.extend(counts.keys());
    for number in with_states.iter() {
        counts.entry(*number).or_default();
    }
    counts
}

struct Rules {
    ipfw: Ipfw,
    memory: Charts<Memory>,
    packets: DynChart,
    bytes: DynChart,
    active: DynChart,
    expired: DynChart,
    with_states: BTreeSet<u32>,
}

impl Rules {
    fn show(&mut self, cx: &Cx<'_>, all: &Configuration) {
        let memory = Memory {
            dynamic: all.states_size as u64,
            rules: all.size.saturating_sub(all.states_size) as u64,
        };
        self.memory.update(cx, &memory);

        let ids = all.rules.iter();
        let ids: Vec<String> = ids
            .map(|rule| format!("{}_{}", rule.number, rule.id))
            .collect();
        let counters = || ids.iter().zip(&all.rules);
        let counter = |id, value| dimension(id, Algorithm::Incremental, value);
        self.packets
            .update(cx, counters().map(|(id, rule)| counter(id, rule.packets)));
        self.bytes
            .update(cx, counters().map(|(id, rule)| counter(id, rule.bytes)));

        let counts = states_of_rules(all, &mut self.with_states);
        let numbers: Vec<String> = counts.keys().map(u32::to_string).collect();
        let states = || numbers.iter().zip(counts.values());
        let gauge = |id, value| dimension(id, Algorithm::Absolute, value);
        self.active
            .update(cx, states().map(|(id, (active, _))| gauge(id, *active)));
        self.expired
            .update(cx, states().map(|(id, (_, expired))| gauge(id, *expired)));
    }

    fn end_charts(&mut self) {
        self.memory.obsolete();
        self.packets.obsolete();
        self.bytes.obsolete();
        self.active.obsolete();
        self.expired.obsolete();
    }
}

impl Module for Rules {
    fn collect(&mut self, cx: &Cx<'_>) -> Result<(), Failure> {
        match self.ipfw.configuration() {
            Ok(all) => {
                self.show(cx, &all);
                Ok(())
            }
            Err(error) => {
                // the module was unloaded, and its rules with it
                if error.raw_os_error() == Some(libc::ENOPROTOOPT) {
                    self.end_charts();
                }
                Err(error.into())
            }
        }
    }
}

fn start(env: &Env) -> Result<Box<dyn Module>, Failure> {
    let memory = env.table(&MEMORY);
    let [packets, bytes, active, expired] =
        [&PACKETS, &BYTES, &ACTIVE, &EXPIRED].map(|def| env.dynamic(def));
    if memory.is_all_off()
        && [&packets, &bytes, &active, &expired]
            .iter()
            .all(|table| table.toggle() == crate::Toggle::No)
    {
        return Err(Failure::disable("all charts are switched off"));
    }
    let mut ipfw = Ipfw::open().map_err(Failure::disable)?;
    ipfw.configuration().map_err(Failure::disable)?;
    Ok(Box::new(Rules {
        ipfw,
        memory: memory.charts(Instance::default()),
        packets: packets.chart(Instance::default()),
        bytes: bytes.chart(Instance::default()),
        active: active.chart(Instance::default()),
        expired: expired.chart(Instance::default()),
        with_states: BTreeSet::new(),
    }))
}

#[cfg(test)]
mod tests {
    use nd_sys::freebsd::network::{Rule, State};

    use super::*;

    #[test]
    fn a_rule_that_had_states_shows_zero_until_it_is_gone() {
        let rule = |number| Rule {
            number,
            id: 1,
            packets: 0,
            bytes: 0,
        };
        let state = |expired| State { rule: 100, expired };
        let mut all = Configuration {
            rules: vec![rule(100), rule(65535)],
            states: vec![state(false), state(false), state(true)],
            ..Configuration::default()
        };
        let mut known = BTreeSet::new();
        let counts = |all: &Configuration, known: &mut BTreeSet<u32>| {
            Vec::from_iter(states_of_rules(all, known))
        };
        assert_eq!(counts(&all, &mut known), [(100, (2, 1))]);
        all.states.clear();
        assert_eq!(counts(&all, &mut known), [(100, (0, 0))]);
        all.rules.remove(0);
        assert!(counts(&all, &mut known).is_empty());
    }
}
