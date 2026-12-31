// SPDX-License-Identifier: GPL-3.0-or-later
//! The state of the audit subsystem: its queue, the events it lost and how it is set.

use std::io;

use nd_plugin::{
    ChartDef, Charts, Cx, Env, Failure, Instance, Module, ModuleDef, Start, Value, dim,
};

use crate::Shared;

mod netlink;

use netlink::Status;

pub const MODULE: ModuleDef<Shared> =
    ModuleDef::new("debugfs.plugin", "audit", Start::Module(start));

/// After so many failures without one success the module is off.
const ATTEMPTS: u32 = 3;

const fn state(is: bool) -> Value {
    Value::Is(is as i64)
}

const LINE: ChartDef<Status> = ChartDef {
    type_id: "audit",
    family: "audit",
    ..ChartDef::LINE
};
const AREA: ChartDef<Status> = ChartDef {
    type_id: "audit",
    family: "audit",
    ..ChartDef::AREA
};
const STACKED: ChartDef<Status> = ChartDef {
    type_id: "audit",
    family: "audit",
    ..ChartDef::STACKED
};

static CHARTS: [ChartDef<Status>; 5] = [
    ChartDef {
        id: "backlog",
        title: "Audit Backlog",
        units: "events",
        priority: 1340,
        dims: &[
            dim("used").absolute(|s: &Status| Value::from(s.backlog)),
            dim("free")
                .hidden()
                .absolute(|s: &Status| Value::from(s.backlog_limit.saturating_sub(s.backlog))),
        ],
        ..STACKED
    },
    ChartDef {
        id: "backlog_utilization",
        title: "Audit Backlog Utilization",
        units: "%",
        priority: 1341,
        dims: &[dim("utilization").scale(1, 100).absolute(|s: &Status| {
            let full = u64::from(s.backlog) * 10_000;
            Value::from(full.checked_div(s.backlog_limit.into()).unwrap_or(0))
        })],
        ..AREA
    },
    ChartDef {
        id: "lost",
        title: "Audit Lost Events",
        units: "events/s",
        priority: 1342,
        dims: &[dim("lost").incremental(|s: &Status| Value::from(s.lost))],
        ..AREA
    },
    ChartDef {
        id: "enabled",
        title: "Audit Enabled State",
        units: "state",
        priority: 1343,
        dims: &[
            dim("disabled").absolute(|s: &Status| state(s.enabled == 0)),
            dim("enabled").absolute(|s: &Status| state(s.enabled == 1)),
            dim("immutable").absolute(|s: &Status| state(s.enabled == 2)),
        ],
        ..LINE
    },
    ChartDef {
        id: "failure",
        title: "Audit Failure Mode",
        units: "state",
        priority: 1344,
        dims: &[
            dim("silent").absolute(|s: &Status| state(s.failure == 0)),
            dim("printk").absolute(|s: &Status| state(s.failure == 1)),
            dim("panic").absolute(|s: &Status| state(s.failure == 2)),
        ],
        ..LINE
    },
];

struct Audit {
    query: fn() -> io::Result<Status>,
    charts: Charts<Status>,
    /// Failures that are still allowed before the module gives up; none after the first success.
    attempts: Option<u32>,
}

impl Audit {
    fn new(env: &Env<Shared>, query: fn() -> io::Result<Status>) -> Self {
        Self {
            query,
            charts: env.table(&CHARTS).charts(Instance::default()),
            attempts: Some(ATTEMPTS),
        }
    }
}

fn start(env: &Env<Shared>) -> Result<Box<dyn Module>, Failure> {
    Ok(Box::new(Audit::new(env, netlink::status)))
}

impl Module for Audit {
    fn collect(&mut self, cx: &Cx<'_>) -> Result<(), Failure> {
        match (self.query)() {
            Ok(status) => {
                self.attempts = None;
                self.charts.update(cx, &status);
                Ok(())
            }
            Err(error) => {
                let why = format!("cannot ask the status of audit: {error}");
                match &mut self.attempts {
                    None => Err(Failure::Skip(why)),
                    Some(left) => {
                        *left = left.saturating_sub(1);
                        if *left == 0 {
                            Err(Failure::Disable(why))
                        } else {
                            Ok(())
                        }
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use nd_plugin::{ChartType, Recorder, Setup, Tick};

    use super::*;

    fn audit(query: fn() -> io::Result<Status>) -> Audit {
        let options = nd_plugin::MemoryOptions::new([]);
        let setup = Setup::<Shared>::bare(options, "".into(), 1);
        Audit::new(&setup.env(&MODULE), query)
    }

    #[test]
    fn the_status_as_charts() {
        let recorder = Recorder::new();
        let mut module = audit(|| {
            Ok(Status {
                enabled: 2,
                failure: 1,
                backlog_limit: 8192,
                lost: 4,
                backlog: 1,
            })
        });
        let cx = Cx {
            sink: &*recorder,
            tick: Tick::read(1),
        };
        module.collect(&cx).unwrap();
        let chart = |id: &str| recorder.chart(&format!("audit.{id}")).unwrap();
        assert_eq!(chart("backlog").value("used"), Some(1));
        assert_eq!(chart("backlog").value("free"), Some(8191));
        assert!(chart("backlog").dimension("free").unwrap().hidden);
        assert_eq!(chart("backlog").kind, ChartType::Stacked);
        assert_eq!(chart("backlog_utilization").value("utilization"), Some(1));
        assert_eq!(chart("lost").value("lost"), Some(4));
        assert_eq!(chart("enabled").value("immutable"), Some(1));
        assert_eq!(chart("enabled").value("enabled"), Some(0));
        assert_eq!(chart("failure").value("printk"), Some(1));
        assert_eq!(chart("lost").context, "audit.lost");
        assert_eq!(chart("lost").family, "audit");
        assert_eq!(chart("failure").priority, 1344);
    }

    #[test]
    fn a_kernel_that_does_not_answer_is_asked_three_times() {
        let recorder = Recorder::new();
        let mut module = audit(|| Err(io::ErrorKind::PermissionDenied.into()));
        let cx = Cx {
            sink: &*recorder,
            tick: Tick::read(1),
        };
        assert!(module.collect(&cx).is_ok());
        assert!(module.collect(&cx).is_ok());
        assert!(matches!(module.collect(&cx), Err(Failure::Disable(_))));
        assert!(recorder.live().is_empty());
    }

    /// What the daemon refuses would disable the plugin.
    #[test]
    fn the_daemon_takes_it() {
        let daemon = nd_plugin_test::TestDaemon::new();
        let sink = nd_plugin::PluginSink::to(daemon.clone());
        let mut module = audit(|| {
            Ok(Status {
                enabled: 1,
                failure: 1,
                backlog_limit: 64,
                lost: 0,
                backlog: 0,
            })
        });
        for _ in 0..2 {
            let cx = Cx {
                sink: &*sink,
                tick: Tick::read(1),
            };
            module.collect(&cx).unwrap();
            nd_plugin::Sink::end_of_tick(&*sink);
        }
        assert_eq!(daemon.charts().len(), 5, "{:?}", daemon.charts());
    }
}
