// SPDX-License-Identifier: GPL-3.0-or-later
//! A module that does no more than to read one value of the kernel and to chart it.

use std::io;

use crate::{ChartDef, Charts, Cx, Env, Failure, Instance, Module};

/// The charts of one value that the kernel gives, read at each tick.
struct Sampled<S: 'static> {
    charts: Charts<S>,
    read: fn() -> io::Result<S>,
}

impl<S: 'static> Module for Sampled<S> {
    fn collect(&mut self, cx: &Cx<'_>) -> Result<(), Failure> {
        let sample = (self.read)()?;
        self.charts.update(cx, &sample);
        Ok(())
    }
}

/// A module of `table`. It ends when its options want no chart, or when the system does not have the value.
pub(in crate::modules) fn sampled<S: 'static>(
    env: &Env,
    table: &'static [ChartDef<S>],
    read: fn() -> io::Result<S>,
) -> Result<Box<dyn Module>, Failure> {
    let table = env.table(table);
    if table.is_all_off() {
        return Err(Failure::disable("all its charts are switched off"));
    }
    if let Err(error) = read() {
        return Err(Failure::disable(error.to_string()));
    }
    let charts = table.charts(Instance::default());
    Ok(Box::new(Sampled { charts, read }))
}
