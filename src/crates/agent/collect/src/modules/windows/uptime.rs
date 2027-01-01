// SPDX-License-Identifier: GPL-3.0-or-later
//! The time since the machine started, with the time that it slept.

use super::{Collector, Env, ModuleDef, windows_module};
use crate::{Charts, Cx, Failure, Instance, Module, common::UPTIME};

pub(super) const MODULE: ModuleDef = windows_module::<Uptime>("GetSystemUptime");

struct Uptime(Charts<i64>);

impl Collector for Uptime {
    fn start(env: &Env) -> Result<Box<dyn Module>, Failure> {
        Ok(Box::new(Self(
            env.table(&UPTIME).charts(Instance::default()),
        )))
    }
}

impl Module for Uptime {
    fn collect(&mut self, cx: &Cx<'_>) -> Result<(), Failure> {
        let uptime = nd_sys::since_boot().as_millis();
        self.0
            .update(cx, &i64::try_from(uptime).unwrap_or(i64::MAX));
        Ok(())
    }
}
