// SPDX-License-Identifier: GPL-3.0-or-later
//! Requests to flush a software RAID device (`md`), for each device. The program runs at the function `md_flush_request` of the kernel,
//! which the RAID driver calls when somebody wants the data to be on the disks.

use std::collections::BTreeMap;

use nd_plugin::{ChartDef, Cx, DynChart, Env, Failure, Instance, Module, dyn_dim};

use crate::{
    Shared, core, counters,
    programs::{Opened, Subject, unread},
};

const NAME: &str = "mdflush";

/// By the number of the device: how many requests.
const MAP: &str = "tbl_mdflush";

static SUBJECT: Subject<'static> = Subject {
    legacy: NAME,
    legacy_extras: &[],
    core: NAME,
    points: &core::mdflush,
    processes: None,
};

/// One dimension for each device that was flushed, so there is no chart without any.
static CHART: ChartDef<()> = ChartDef {
    type_id: "mdstat",
    id: "mdstat_flush",
    context: "mdstat.mdstat_flush",
    family: "flush (eBPF)",
    title: "MD flushes",
    units: "flushes",
    priority: 2101,
    ..ChartDef::STACKED
};

/// Where the numbers come from: the kernel, or a test.
trait Source {
    fn flushes(&mut self) -> Result<BTreeMap<u32, u64>, Failure>;
}

impl Source for Opened {
    fn flushes(&mut self) -> Result<BTreeMap<u32, u64>, Failure> {
        let entries = counters::hash::<u32, [u64; 1]>(self.map(MAP)?).map_err(unread)?;
        let total = |(device, copies): (u32, Vec<[u64; 1]>)| {
            let [flushes] = counters::sum(copies.iter());
            (device, flushes)
        };
        Ok(entries.into_iter().map(total).collect())
    }
}

pub fn start(env: &Env<Shared>) -> Result<Box<dyn Module>, Failure> {
    let opened = env.shared().open(NAME, &SUBJECT)?;
    with_source(env, Box::new(opened))
}

fn with_source(env: &Env<Shared>, source: Box<dyn Source>) -> Result<Box<dyn Module>, Failure> {
    Ok(Box::new(Running {
        every: env.shared().module(NAME)?.settings.every,
        source,
        chart: env.dynamic(&CHART).chart(Instance::default()),
    }))
}

struct Running {
    every: u32,
    source: Box<dyn Source>,
    chart: DynChart,
}

impl Module for Running {
    fn every(&self) -> u32 {
        self.every
    }

    fn collect(&mut self, cx: &Cx<'_>) -> Result<(), Failure> {
        let flushes = self.source.flushes()?;
        let devices: Vec<(String, u64)> = flushes
            .into_iter()
            .map(|(device, flushes)| (format!("md{device}"), flushes))
            .collect();
        let dims = devices
            .iter()
            .map(|(name, flushes)| dyn_dim(name).incremental(*flushes));
        self.chart.update(cx, dims);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::{cell::RefCell, rc::Rc};

    use super::*;
    use crate::test_host::{TestHost, settings};

    #[derive(Clone, Default)]
    struct Numbers(Rc<RefCell<BTreeMap<u32, u64>>>);

    impl Source for Numbers {
        fn flushes(&mut self) -> Result<BTreeMap<u32, u64>, Failure> {
            Ok(self.0.borrow().clone())
        }
    }

    #[test]
    fn a_chart_only_when_something_was_flushed() {
        let host = TestHost::new(NAME, settings(), "");
        let numbers = Numbers::default();
        let mut rig = host.rig(|env| with_source(env, Box::new(numbers.clone())));
        rig.collect().unwrap();
        assert!(rig.recorder.chart("mdstat.mdstat_flush").is_none());

        numbers.0.borrow_mut().extend([(0, 3), (127, 50)]);
        rig.after(10).unwrap();
        let chart = rig.recorder.chart("mdstat.mdstat_flush").unwrap();
        assert_eq!(
            (chart.value("md0"), chart.value("md127")),
            (Some(3), Some(50))
        );
        assert_eq!(chart.family, "flush (eBPF)");
    }
}
