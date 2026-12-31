// SPDX-License-Identifier: GPL-3.0-or-later
//! Calls of the system calls `mount` and `umount`, and those of them that failed, for the whole host. The programs run where the kernel
//! enters and leaves these two system calls.

use nd_plugin::{ChartDef, Charts, Cx, Env, Failure, Instance, Module, dim};

use crate::{
    Shared, core,
    programs::{Method, Opened, Subject},
};

static SUBJECT: Subject<'static> = Subject {
    legacy: "mount",
    legacy_extras: &[],
    core: "mount",
    points: &core::mount,
    processes: None,
};

/// The map with the four totals of the host.
const TOTALS: &str = "tbl_mount";

// The order of the totals in the map.
const MOUNTS: usize = 0;
const UMOUNTS: usize = 1;
const MOUNT_ERRORS: usize = 2;
const UMOUNT_ERRORS: usize = 3;

type Totals = [u64; 4];

static CALLS: [ChartDef<Totals>; 1] = [ChartDef {
    id: "call",
    context: "mount_points.call",
    title: "Calls to mount and umount syscalls",
    priority: 2190,
    dims: &[
        dim("mount").incremental(|totals: &Totals| totals[MOUNTS].into()),
        dim("umount").incremental(|totals: &Totals| totals[UMOUNTS].into()),
    ],
    ..CHART
}];

static ERRORS: [ChartDef<Totals>; 1] = [ChartDef {
    id: "error",
    context: "mount_points.error",
    title: "Errors to mount and umount file systems",
    priority: 2191,
    dims: &[
        dim("mount").incremental(|totals: &Totals| totals[MOUNT_ERRORS].into()),
        dim("umount").incremental(|totals: &Totals| totals[UMOUNT_ERRORS].into()),
    ],
    ..CHART
}];

const CHART: ChartDef<Totals> = ChartDef {
    type_id: "mount_points",
    family: "mount (eBPF)",
    units: "calls/s",
    ..ChartDef::LINE
};

/// Where the numbers come from: the kernel, or a test.
trait Source {
    fn totals(&mut self) -> Result<Totals, Failure>;
}

impl Source for Opened {
    fn totals(&mut self) -> Result<Totals, Failure> {
        Opened::totals(self, TOTALS)
    }
}

pub fn start(env: &Env<Shared>) -> Result<Box<dyn Module>, Failure> {
    let opened = env.shared().open("mount", &SUBJECT)?;
    let settings = &env.shared().module("mount")?.settings;
    let errors = counts_errors(opened.method, settings.errors);
    with_source(env, Box::new(opened), errors)
}

/// The CO-RE programs always see how a call ended. Of the legacy files only those that are chosen for `errors` do.
fn counts_errors(method: Method, errors: bool) -> bool {
    errors || matches!(method, Method::Core(_))
}

fn with_source(
    env: &Env<Shared>,
    source: Box<dyn Source>,
    errors: bool,
) -> Result<Box<dyn Module>, Failure> {
    let every = env.shared().module("mount")?.settings.every;
    let mut tables = vec![&CALLS];
    if errors {
        tables.push(&ERRORS);
    }
    let charts = tables
        .into_iter()
        .map(|defs| env.table(defs).charts(Instance::default()))
        .collect();
    Ok(Box::new(Mount {
        every,
        source,
        charts,
    }))
}

struct Mount {
    every: u32,
    source: Box<dyn Source>,
    charts: Vec<Charts<Totals>>,
}

impl Module for Mount {
    fn every(&self) -> u32 {
        self.every
    }

    fn collect(&mut self, cx: &Cx<'_>) -> Result<(), Failure> {
        let totals = self.source.totals()?;
        for charts in &mut self.charts {
            charts.update(cx, &totals);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::{cell::Cell, rc::Rc};

    use nd_plugin::Rig;

    use super::*;
    use crate::{
        core::Way,
        test_host::{TestHost, settings},
    };

    struct Fixture(Rc<Cell<Totals>>);

    impl Source for Fixture {
        fn totals(&mut self) -> Result<Totals, Failure> {
            Ok(self.0.get())
        }
    }

    fn rig(numbers: &Rc<Cell<Totals>>, errors: bool) -> Rig {
        let host = TestHost::new("mount", settings(), "");
        host.rig(|env| with_source(env, Box::new(Fixture(numbers.clone())), errors))
    }

    #[test]
    fn calls_and_errors() {
        let numbers = Rc::new(Cell::new([7, 5, 2, 1]));
        let mut rig = rig(&numbers, true);
        rig.collect().unwrap();

        let calls = rig.recorder.chart("mount_points.call").unwrap();
        assert_eq!(
            (calls.value("mount"), calls.value("umount")),
            (Some(7), Some(5))
        );
        assert_eq!(calls.context, "mount_points.call");
        assert_eq!(calls.family, "mount (eBPF)");
        assert_eq!(calls.title, "Calls to mount and umount syscalls");
        assert_eq!((calls.units.as_str(), calls.priority), ("calls/s", 2190));

        let errors = rig.recorder.chart("mount_points.error").unwrap();
        assert_eq!(
            (errors.value("mount"), errors.value("umount")),
            (Some(2), Some(1))
        );
        assert_eq!(errors.context, "mount_points.error");
        assert_eq!(errors.title, "Errors to mount and umount file systems");
        assert_eq!(errors.priority, 2191);

        numbers.set([9, 5, 3, 1]);
        rig.after(10).unwrap();
        let calls = rig.recorder.chart("mount_points.call").unwrap();
        assert_eq!(calls.value("mount"), Some(9));
    }

    #[test]
    fn no_chart_of_errors_that_nobody_counts() {
        let numbers = Rc::new(Cell::new([1, 1, 0, 0]));
        let mut rig = rig(&numbers, false);
        rig.collect().unwrap();
        assert_eq!(rig.recorder.live(), ["mount_points.call"]);
    }

    #[test]
    fn which_programs_count_errors() {
        assert!(counts_errors(Method::Core(Way::Trampoline), false));
        assert!(counts_errors(Method::Core(Way::Probe), false));
        assert!(!counts_errors(Method::Legacy, false));
        assert!(counts_errors(Method::Legacy, true));
    }
}
