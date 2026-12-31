// SPDX-License-Identifier: GPL-3.0-or-later
//! What happens at each tick: the kernel is asked for the three things, and the charts get them.

use nd_plugin::{
    Algorithm, Charts, Cx, DimensionSpec, DynChart, DynDim, Env, Failure, Instance, Module,
    ModuleDef, Start,
};

use crate::charts;
use crate::conntrack::{self, Sums};
use crate::kernel::{self, Kernel};
use crate::nfacct::{self, Object};
use crate::source::{Reading, Source};

pub const MODULE: ModuleDef = ModuleDef {
    module: "",
    ..ModuleDef::new("nfacct.plugin", "nfacct", Start::Module(start))
};

/// The divisor of the bytes, which makes the kilobytes of the chart.
const KILO: i32 = 1000;

struct Netfilter {
    kernel: Box<dyn Kernel>,
    objects: Source<Vec<Object>>,
    connections: Source<Sums>,
    expectations: Source<Sums>,
    packets: DynChart,
    bytes: DynChart,
    connection_charts: Charts<Sums>,
    expectation_charts: Charts<Sums>,
}

fn start(env: &Env) -> Result<Box<dyn Module>, Failure> {
    Ok(Box::new(Netfilter::new(env, Box::new(kernel::client()))))
}

/// The value of a source, and a line in the log when it got into trouble.
fn value<T>(source: &mut Source<T>, kernel: &mut dyn Kernel, what: &str) -> Option<T> {
    match source.read(kernel) {
        Reading::Value(value) => Some(value),
        Reading::Nothing => None,
        Reading::Trouble(error) => {
            if source.is_off() {
                tracing::error!("cannot read {what}, not asking again: {error}");
            } else {
                tracing::warn!("cannot read {what}: {error}");
            }
            None
        }
    }
}

/// One dimension for each object, named like it.
fn dimensions(
    objects: &[Object],
    divisor: i32,
    of: fn(&Object) -> u64,
) -> impl Iterator<Item = DynDim<'_>> {
    objects.iter().map(move |object| DynDim {
        spec: DimensionSpec {
            id: &object.name,
            name: "",
            algorithm: Algorithm::Incremental,
            multiplier: 1,
            divisor,
            hidden: false,
        },
        value: of(object).into(),
    })
}

impl Netfilter {
    fn new(env: &Env, kernel: Box<dyn Kernel>) -> Self {
        let objects = |def| env.dynamic(def).chart(Instance::default());
        Self {
            kernel,
            objects: Source::new(nfacct::objects),
            connections: Source::new(conntrack::connections),
            expectations: Source::new(conntrack::expectations),
            packets: objects(&charts::PACKETS),
            bytes: objects(&charts::BYTES),
            connection_charts: env.table(&charts::CONNECTIONS).charts(Instance::default()),
            expectation_charts: env.table(&charts::EXPECTATIONS).charts(Instance::default()),
        }
    }
}

impl Module for Netfilter {
    fn collect(&mut self, cx: &Cx<'_>) -> Result<(), Failure> {
        let kernel = self.kernel.as_mut();

        if let Some(objects) = value(&mut self.objects, kernel, "the accounting objects") {
            self.packets
                .update(cx, dimensions(&objects, 1, |object| object.packets));
            self.bytes
                .update(cx, dimensions(&objects, KILO, |object| object.bytes));
        }
        if let Some(sums) = value(&mut self.connections, kernel, "connection statistics") {
            self.connection_charts.update(cx, &sums);
        }
        if let Some(sums) = value(&mut self.expectations, kernel, "expectation statistics") {
            self.expectation_charts.update(cx, &sums);
        }

        if self.objects.is_off() && self.connections.is_off() && self.expectations.is_off() {
            return Err(Failure::disable(
                "the kernel gives nothing; CAP_NET_ADMIN is needed",
            ));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;
