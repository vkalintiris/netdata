// SPDX-License-Identifier: GPL-3.0-or-later
//! Processes that the kernel kills because memory ran out, for each application, cgroup and service. The program runs at the tracepoint
//! `oom/mark_victim` and notes the id of the process; the plugin takes the ids out, and whose process each was it knows from before.

use std::sync::Arc;

use aya::maps::{HashMap, Map, MapError, PerCpuHashMap};
use nd_plugin::{ChartDef, ChartType, Cx, Env, Failure, Module, dim};

use crate::{
    Shared, counters,
    owners::{Defs, PerApp, PerCgroup, add},
    programs::{Opened, Subject, from_sections, unread},
    scopes::{apps::Processes, cgroups::Known},
};

const NAME: &str = "oomkill";

/// The ids of the killed processes. It has room for 64, so it is emptied at each reading.
const MAP: &str = "tbl_oomkill";

static SUBJECT: Subject<'static> = Subject {
    legacy: NAME,
    legacy_extras: &[],
    core: NAME,
    points: &from_sections,
    processes: None,
};

/// The kills of one application, cgroup or service in one interval.
type Kills = [u64; 1];

static DEFS: Defs<1> = Defs {
    app: &[ChartDef {
        type_id: "app",
        id: "{}_ebpf_oomkill",
        context: "app.ebpf_oomkill",
        title: "Processes OOM kills.",
        priority: 20072,
        ..CHART
    }],
    cgroup: &[ChartDef {
        type_id: "{}",
        id: "_ebpf_oomkill",
        context: "cgroup.oomkills",
        title: "Cgroup OOM kills.",
        priority: 45600,
        kind: ChartType::Line,
        ..CHART
    }],
    service: &[ChartDef {
        type_id: "{}",
        id: "_ebpf_oomkill",
        context: "systemd.oomkills",
        title: "Systemd service OOM kills.",
        priority: 20191,
        ..CHART
    }],
};

const CHART: ChartDef<Kills> = ChartDef {
    family: "mem",
    units: "kills/s",
    // not a rate: an alert waits for the first kill, and one is one at any interval
    dims: &[dim("kills").absolute(|[kills]| (*kills).into())],
    ..ChartDef::STACKED
};

/// Where the numbers come from: the kernel, or a test.
trait Source {
    /// The processes that were killed since the last call.
    fn take(&mut self) -> Result<Vec<u32>, Failure>;
}

impl Source for Opened {
    fn take(&mut self) -> Result<Vec<u32>, Failure> {
        let entries = counters::hash::<u32, u8>(self.map(MAP)?).map_err(unread)?;
        let killed: Vec<u32> = entries.into_keys().collect();
        remove(self.map_mut(MAP)?, &killed).map_err(unread)?;
        Ok(killed)
    }
}

/// An id that stays would be counted again, and takes room.
fn remove(map: &mut Map, processes: &[u32]) -> Result<(), MapError> {
    let gone = |removed: Result<(), MapError>| match removed {
        Err(MapError::KeyNotFound) => Ok(()),
        removed => removed,
    };
    match map {
        Map::PerCpuHashMap(_) => {
            let mut map = PerCpuHashMap::<_, u32, u8>::try_from(map)?;
            processes.iter().try_for_each(|id| gone(map.remove(id)))
        }
        _ => {
            let mut map = HashMap::<_, u32, u8>::try_from(map)?;
            processes.iter().try_for_each(|id| gone(map.remove(id)))
        }
    }
}

/// Who ran where, at one time. A killed process is soon gone from the lists, so those of the last reading are kept.
#[derive(Clone)]
struct Seen {
    processes: Arc<Processes>,
    cgroups: Arc<Known>,
}

impl Seen {
    fn now(shared: &Shared) -> Self {
        Self {
            processes: shared.apps.processes(),
            cgroups: shared.cgroups.known(),
        }
    }
}

pub fn start(env: &Env<Shared>) -> Result<Box<dyn Module>, Failure> {
    // there is no chart of the whole host, so without these nothing would be shown
    if !env.shared().module(NAME)?.settings.per_process() {
        return Err(Failure::disable(
            "charts for applications and cgroups are both switched off",
        ));
    }
    let opened = env.shared().open(NAME, &SUBJECT)?;
    with_source(env, Box::new(opened))
}

fn with_source(env: &Env<Shared>, source: Box<dyn Source>) -> Result<Box<dyn Module>, Failure> {
    let settings = &env.shared().module(NAME)?.settings;
    Ok(Box::new(Running {
        env: env.clone(),
        every: settings.every,
        source,
        before: Seen::now(env.shared()),
        apps: settings.apps.then(|| PerApp::new(env, &[&DEFS])),
        cgroups: settings.cgroups.then(|| PerCgroup::new(env, &[&DEFS])),
    }))
}

struct Running {
    env: Env<Shared>,
    every: u32,
    source: Box<dyn Source>,
    before: Seen,
    apps: Option<PerApp<1>>,
    cgroups: Option<PerCgroup<1>>,
}

impl Module for Running {
    fn every(&self) -> u32 {
        self.every
    }

    fn collect(&mut self, cx: &Cx<'_>) -> Result<(), Failure> {
        let killed = self.source.take()?;
        let shared = self.env.shared();
        let now = Seen::now(shared);
        let before = std::mem::replace(&mut self.before, now.clone());
        if let Some(apps) = &mut self.apps {
            apps.begin_again();
        }
        if let Some(cgroups) = &mut self.cgroups {
            cgroups.begin_again();
        }
        for process in &killed {
            if let Some(apps) = &mut self.apps {
                let app = before.processes.app_of(*process);
                let app = app.or_else(|| now.processes.app_of(*process));
                // a thread, or a process that lived too short to be seen
                let app = app.unwrap_or_else(|| shared.apps.of_other(*process, b""));
                add(&mut apps.owner(app, &shared.apps).total, &[1]);
            }
            if let Some(cgroups) = &mut self.cgroups {
                let cgroup = before.cgroups.of(*process);
                if let Some(cgroup) = cgroup.or_else(|| now.cgroups.of(*process)) {
                    add(&mut cgroups.owner(cgroup).total, &[1]);
                }
            }
        }
        if let Some(apps) = &mut self.apps {
            apps.show(cx, &shared.apps, &now.processes);
        }
        if let Some(cgroups) = &mut self.cgroups {
            cgroups.show(cx, &now.cgroups);
        }
        let module = shared.module(NAME)?;
        module.count_rows(killed.len(), killed.len(), killed.len());
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::{cell::RefCell, rc::Rc};

    use super::*;
    use crate::{
        config::Settings,
        test_host::{TestHost, settings},
    };

    #[derive(Clone, Default)]
    struct Numbers(Rc<RefCell<Vec<u32>>>);

    impl Source for Numbers {
        fn take(&mut self) -> Result<Vec<u32>, Failure> {
            Ok(std::mem::take(&mut self.0.borrow_mut()))
        }
    }

    fn rig(host: &TestHost, numbers: &Numbers) -> nd_plugin::Rig {
        host.rig(|env| with_source(env, Box::new(numbers.clone())))
    }

    fn kills(rig: &nd_plugin::Rig, chart: &str) -> Option<i64> {
        rig.recorder.chart(chart).unwrap().value("kills")
    }

    #[test]
    fn the_owner_of_a_process_that_is_gone() {
        let host = TestHost::new(NAME, settings(), "sql: sqld\n");
        host.begin(10, "sqld");
        host.begin(11, "sshd");
        host.set_cgroups(&[("cgroup_web", &[10]), ("systemd_ssh", &[11])]);
        let numbers = Numbers::default();
        let mut rig = rig(&host, &numbers);
        rig.collect().unwrap();
        assert_eq!(kills(&rig, "app.sql_ebpf_oomkill"), Some(0));
        assert_eq!(kills(&rig, "cgroup_web._ebpf_oomkill"), Some(0));

        // killed, and gone from all lists before the plugin reads
        host.end(10);
        host.set_cgroups(&[("cgroup_web", &[]), ("systemd_ssh", &[11])]);
        numbers.0.borrow_mut().push(10);
        rig.after(10).unwrap();
        assert_eq!(kills(&rig, "app.sql_ebpf_oomkill"), Some(1));
        assert_eq!(kills(&rig, "app.other_ebpf_oomkill"), Some(0));
        assert_eq!(kills(&rig, "cgroup_web._ebpf_oomkill"), Some(1));
        assert_eq!(kills(&rig, "systemd_ssh._ebpf_oomkill"), Some(0));
        let service = rig.recorder.chart("systemd_ssh._ebpf_oomkill").unwrap();
        assert_eq!(service.context, "systemd.oomkills");
        assert_eq!(service.label("service_name"), Some("ssh"));

        rig.after(10).unwrap();
        assert_eq!(kills(&rig, "app.sql_ebpf_oomkill"), Some(0));
        assert_eq!(kills(&rig, "cgroup_web._ebpf_oomkill"), Some(0));
        let module = host.shared().module(NAME).unwrap();
        assert_eq!(module.removed.get(), 1);
    }

    #[test]
    fn processes_that_nobody_saw() {
        let only_apps = Settings {
            cgroups: false,
            ..settings()
        };
        let host = TestHost::new(NAME, only_apps, "sql: sqld\n");
        host.begin(11, "sshd");
        let numbers = Numbers::default();
        let mut rig = rig(&host, &numbers);
        rig.collect().unwrap();
        numbers.0.borrow_mut().extend([98, 99]);
        rig.after(10).unwrap();
        assert_eq!(kills(&rig, "app.other_ebpf_oomkill"), Some(2));
        assert!(rig.recorder.chart("cgroup_web._ebpf_oomkill").is_none());
    }
}
