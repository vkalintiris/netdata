// SPDX-License-Identifier: GPL-3.0-or-later
//! The network of Windows: the packets of IP, TCP, UDP and ICMP, the interfaces with `system.net`, and the rows of the
//! Function `network-interfaces`. All objects are read at once.
//!
//! The protocols are in [`protocols`], the interfaces in [`interfaces`]. What Windows says about an adapter besides its
//! counters is asked in [`adapters`].

mod adapters;
mod interfaces;
mod protocols;
#[cfg(test)]
mod tests;

use nd_collect_framework::perf::Query;

use self::{interfaces::Interfaces, protocols::Protocols};
use super::{Collector, Env, ModuleDef, windows_module};
use crate::{Cx, Failure, Module};

pub(super) const MODULE: ModuleDef = windows_module::<Network>("PerflibNetwork");

struct Network {
    query: Query,
    protocols: Protocols,
    interfaces: Interfaces,
}

impl Network {
    fn new(env: &Env, adapters: adapters::Source) -> Self {
        let objects: Vec<_> = protocols::objects().chain(interfaces::OBJECTS).collect();
        Self {
            query: env.shared().perflib.query(&objects),
            protocols: Protocols::new(env),
            interfaces: Interfaces::new(env, adapters),
        }
    }
}

impl Collector for Network {
    fn start(env: &Env) -> Result<Box<dyn Module>, Failure> {
        Ok(Box::new(Self::new(env, adapters::of_this_machine)))
    }
}

impl Module for Network {
    fn collect(&mut self, cx: &Cx<'_>) -> Result<(), Failure> {
        let snapshot = self.query.read(cx.tick.uptime)?;
        self.interfaces.collect(cx, &snapshot)?;
        self.protocols.collect(cx, &snapshot)
    }
}
