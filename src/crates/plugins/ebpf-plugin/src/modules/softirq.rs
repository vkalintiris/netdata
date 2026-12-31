// SPDX-License-Identifier: GPL-3.0-or-later
//! Time that the kernel spends on each of its ten kinds of software interrupts. The programs run at the tracepoints `irq/softirq_entry`
//! and `irq/softirq_exit`, and add up the time between the two on each processor.

use nd_plugin::{ChartDef, Charts, Cx, Env, Failure, Instance, Module, dim};

use crate::{
    Shared, counters,
    programs::{Opened, Subject, from_sections, unread},
};

const NAME: &str = "softirq";

/// The number of kinds, in the order of the kernel.
const KINDS: usize = 10;

/// One entry for each kind: the time in microseconds, and when the last one began.
const MAP: &str = "tbl_softirq";

static SUBJECT: Subject<'static> = Subject {
    legacy: NAME,
    legacy_extras: &[],
    core: NAME,
    points: &from_sections,
    processes: None,
};

/// Microseconds of each kind.
type Times = [u64; KINDS];

/// The programs count microseconds, the chart shows milliseconds.
static CHARTS: [ChartDef<Times>; 1] = [ChartDef {
    type_id: "system",
    id: "softirq_latency",
    context: "system.softirq_latency",
    family: "softirqs",
    title: "Software IRQ latency",
    units: "milliseconds",
    priority: 951,
    dims: &[
        dim("HI").scale(1, 1000).incremental(|t| t[0].into()),
        dim("TIMER").scale(1, 1000).incremental(|t| t[1].into()),
        dim("NET_TX").scale(1, 1000).incremental(|t| t[2].into()),
        dim("NET_RX").scale(1, 1000).incremental(|t| t[3].into()),
        dim("BLOCK").scale(1, 1000).incremental(|t| t[4].into()),
        dim("IRQ_POLL").scale(1, 1000).incremental(|t| t[5].into()),
        dim("TASKLET").scale(1, 1000).incremental(|t| t[6].into()),
        dim("SCHED").scale(1, 1000).incremental(|t| t[7].into()),
        dim("HRTIMER").scale(1, 1000).incremental(|t| t[8].into()),
        dim("RCU").scale(1, 1000).incremental(|t| t[9].into()),
    ],
    ..ChartDef::STACKED
}];

/// What a program of an old kernel (3.10) adds when it measures a time below zero: about 2^64 nanoseconds, in microseconds.
const BELOW_ZERO: u64 = u64::MAX / 1000;
/// More microseconds than any host can spend between two readings.
const IMPOSSIBLE: u64 = 1 << 50;

/// A time that the kernel adds up, without the jumps of [`BELOW_ZERO`].
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct Spent {
    /// As in the kernel at the last reading.
    in_kernel: u64,
    total: u64,
}

impl Spent {
    /// Takes the next reading of the kernel, and gives the total for the chart, which never goes back.
    pub(super) fn read(&mut self, in_kernel: u64) -> u64 {
        // what is left after the jumps is the time that was added besides them
        let growth = in_kernel.wrapping_sub(self.in_kernel) % BELOW_ZERO;
        self.in_kernel = in_kernel;
        if growth < IMPOSSIBLE {
            self.total = self.total.wrapping_add(growth);
        }
        self.total
    }
}

/// Where the numbers come from: the kernel, or a test.
trait Source {
    fn times(&mut self) -> Result<Times, Failure>;
}

impl Source for Opened {
    fn times(&mut self) -> Result<Times, Failure> {
        let entries = counters::array::<2>(self.map(MAP)?).map_err(unread)?;
        let mut times = [0; KINDS];
        for (time, [spent, _began]) in times.iter_mut().zip(entries) {
            *time = spent;
        }
        Ok(times)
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
        spent: [Spent::default(); KINDS],
        charts: env.table(&CHARTS).charts(Instance::default()),
    }))
}

struct Running {
    every: u32,
    source: Box<dyn Source>,
    spent: [Spent; KINDS],
    charts: Charts<Times>,
}

impl Module for Running {
    fn every(&self) -> u32 {
        self.every
    }

    fn collect(&mut self, cx: &Cx<'_>) -> Result<(), Failure> {
        let mut times = self.source.times()?;
        for (time, spent) in times.iter_mut().zip(&mut self.spent) {
            *time = spent.read(*time);
        }
        self.charts.update(cx, &times);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::{cell::Cell, rc::Rc};

    use super::*;
    use crate::test_host::{TestHost, settings};

    struct Numbers(Rc<Cell<Times>>);

    impl Source for Numbers {
        fn times(&mut self) -> Result<Times, Failure> {
            Ok(self.0.get())
        }
    }

    #[test]
    fn milliseconds_of_each_kind() {
        let host = TestHost::new(NAME, settings(), "");
        let numbers = Rc::new(Cell::new([1, 2, 3, 4, 5, 6, 7, 8, 9, 10]));
        let mut rig = host.rig(|env| with_source(env, Box::new(Numbers(numbers.clone()))));
        rig.collect().unwrap();
        let chart = rig.recorder.chart("system.softirq_latency").unwrap();
        assert_eq!((chart.value("HI"), chart.value("RCU")), (Some(1), Some(10)));
        let net = chart.dimension("NET_RX").unwrap();
        assert_eq!((net.multiplier, net.divisor), (1, 1000));
        assert_eq!(chart.units, "milliseconds");
    }

    #[test]
    fn a_time_below_zero_is_not_counted() {
        let mut spent = Spent::default();
        assert_eq!(spent.read(100), 100);
        // one jump, and 50 microseconds of others
        assert_eq!(spent.read(150 + BELOW_ZERO), 150);
        // two jumps
        assert_eq!(spent.read(160 + 3 * BELOW_ZERO), 160);
        // a jump alone, a little short of the full one
        assert_eq!(spent.read(159 + 4 * BELOW_ZERO), 160);
        assert_eq!(spent.read(169 + 4 * BELOW_ZERO), 170);
    }

    #[test]
    fn a_jump_before_the_first_reading() {
        assert_eq!(Spent::default().read(BELOW_ZERO + 7), 7);
    }
}
