// SPDX-License-Identifier: GPL-3.0-or-later
use std::{
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use app_groups::AppGroups;
use nd_plugin::{
    Failure, MemoryOptions, Module, ModuleDef, Recorded, Recorder, Setup, Start, Tick,
};

use super::{own::OwnCharts, *};
use crate::{
    accounting::Accounting,
    names::TargetNames,
    options::Files,
    scan::now,
    system::{System, fake::Fake},
};

fn none(_: &Env) -> Result<Box<dyn Module>, Failure> {
    Err(Failure::disable("not used"))
}

const MODULE: ModuleDef = ModuleDef {
    module: "",
    ..ModuleDef::new("apps.plugin", "apps", Start::Module(none))
};

struct Rig {
    accounting: Accounting<Fake>,
    maker: ChartMaker,
    own: OwnCharts,
    recorder: Arc<Recorder>,
}

impl Rig {
    fn new(settings: Settings) -> Self {
        Self::on(Fake::KNOWN, settings)
    }

    /// Charts as a system that knows this has them.
    fn on(known: Known, settings: Settings) -> Self {
        let setup = Setup::bare(MemoryOptions::new([]), PathBuf::new(), 1);
        let env = setup.env(&MODULE);
        let groups = AppGroups::parse("site: web\nunused: nobody");
        let names = TargetNames::new(Path::new("/nowhere"));
        let system = Fake::default();
        Self {
            accounting: Accounting::new(system, groups, names, settings, 1),
            maker: ChartMaker::new(&env, known, &settings, false),
            own: OwnCharts::new(&env, known, true),
            recorder: Recorder::new(),
        }
    }

    fn system(&mut self) -> &mut Fake {
        &mut self.accounting.system
    }

    fn tick(&mut self) {
        let cx = Cx {
            sink: &*self.recorder,
            tick: Tick {
                now: 0,
                uptime: Duration::ZERO,
                elapsed: Duration::ZERO,
                update_every: 1,
            },
        };
        let accounting = &mut self.accounting;
        accounting.update().unwrap();
        for target in accounting.families.retire(now()) {
            target.charts.unwrap().obsolete();
        }
        self.own.update(&cx, accounting, None, None);
        let moment = Moment {
            shares: accounting.shares,
            ebpf: accounting.ebpf_available,
        };
        for targets in accounting.families.each() {
            self.maker.update(&cx, targets, moment);
        }
    }

    fn chart(&self, id: &str) -> Recorded {
        self.recorder
            .chart(id)
            .unwrap_or_else(|| panic!("no chart {id}"))
    }
}

// users have other numbers on Windows, and no groups
#[cfg(unix)]
#[test]
fn a_target_has_the_charts_of_its_family() {
    let mut rig = Rig::new(Settings::DEFAULT);
    let memory = crate::counters::Memory {
        resident: 300,
        shared: 100,
        ..Default::default()
    };
    let status = &mut rig.system().start(5, 1, "web").status;
    status.memory = memory;
    // nobody has such an id
    (status.user, status.user_group) = (3_999_999_999, 3_999_999_998);
    rig.tick();

    let chart = rig.chart("app.site_mem_private_usage");
    assert_eq!(chart.context, "app.mem_private_usage");
    assert_eq!(
        chart.title,
        "Applications Groups memory usage without shared"
    );
    assert_eq!(chart.label("app_group"), Some("site"));
    assert_eq!((chart.value("mem"), &*chart.module), (Some(200), ""));
    let user = rig.chart("user.3999999999_processes");
    assert_eq!(
        (user.label("user"), user.value("processes")),
        (Some("3999999999"), Some(1))
    );
    let group = rig.chart("usergroup.3999999998_disk_physical_io");
    assert_eq!(group.title, "User Group disk physical IO");
    assert_eq!(group.dimension("writes").unwrap().multiplier, -1);

    // what nobody runs, and what nobody asked for
    for id in [
        "app.unused_processes",
        "app.site_cpu_guest_utilization",
        "app.site_uptime_summary",
        "app.site_estimated_mem_usage",
        "app.site_ebpf_file_open",
    ] {
        assert!(rig.recorder.chart(id).is_none(), "{id}");
    }
    assert_eq!(
        rig.chart("system.processes_state")
            .value("sleeping_interruptible"),
        Some(1)
    );
    assert_eq!(rig.chart("netdata.apps_sizes").value("pids"), Some(1));
}

#[test]
fn windows_has_handles_and_no_more_than_it_tells() {
    let mut rig = Rig::on(Known::WINDOWS, Settings::DEFAULT);
    let status = &mut rig.system().start(5, 1, "web").status;
    (status.handles, status.memory.swap) = (7, 1 << 20);
    status.user = 3_999_999_999;
    rig.tick();
    let handles = rig.chart("app.site_fds_open");
    assert_eq!(
        (handles.value("handles"), handles.value("files")),
        (Some(7), None)
    );
    assert_eq!(handles.title, "Applications Groups open files descriptors");
    let swap = rig.chart("app.site_swap_usage");
    assert_eq!((swap.value("swap"), swap.updates), (Some(1 << 20), 1));
    assert!(swap.title.ends_with("private committed memory"));
    let faults = rig.chart("app.site_mem_page_faults");
    assert!(faults.dimension("minor").is_some() && faults.dimension("major").is_none());
    let user = rig.chart("user.3999999999_processes");
    assert_eq!(user.title, "User Processes processes");
    for id in [
        "app.site_mem_private_usage",
        "app.site_cpu_context_switches",
        "app.site_disk_physical_io",
        "app.site_fds_open_limit",
        "system.processes_state",
    ] {
        assert!(rig.recorder.chart(id).is_none(), "{id}");
    }
}

/// The charts of C there, and neither a limit that is always zero nor switches that nobody counts.
#[cfg(target_os = "macos")]
#[test]
fn macos_has_no_more_than_it_tells() {
    let mut settings = Settings::DEFAULT;
    settings.files = Files::Auto;
    let mut rig = Rig::on(crate::system::Host::KNOWN, settings);
    rig.system().start(5, 1, "web").files = vec!["/a".into()];
    rig.tick();
    let mut of_app: Vec<_> = rig.recorder.charts().into_values().collect();
    of_app.retain(|chart| chart.context.starts_with("app."));
    let mut contexts: Vec<_> = of_app.iter().map(|chart| &*chart.context).collect();
    contexts.sort_unstable();
    let expected = [
        "app.cpu_context_switches",
        "app.cpu_utilization",
        "app.disk_logical_io",
        "app.fds_open",
        "app.mem_page_faults",
        "app.mem_private_usage",
        "app.mem_usage",
        "app.processes",
        "app.threads",
        "app.uptime",
        "app.vmem_usage",
    ];
    assert_eq!(contexts, expected);
    let switches = rig.chart("app.site_cpu_context_switches");
    assert!(switches.dimension("voluntary").is_some());
    assert!(switches.dimension("involuntary").is_none());
    let faults = rig.chart("app.site_mem_page_faults");
    assert!(faults.dimension("minor").is_some() && faults.dimension("major").is_some());
}

#[test]
fn a_target_without_processes_shows_only_that() {
    let mut rig = Rig::new(Settings::DEFAULT);
    rig.system().start(5, 1, "web");
    rig.tick();
    rig.system().processes.clear();
    rig.tick();
    let processes = rig.chart("app.site_processes");
    assert_eq!(
        (processes.value("processes"), processes.updates),
        (Some(0), 2)
    );
    assert_eq!(rig.chart("app.site_mem_usage").updates, 1);
}

#[test]
fn charts_of_files_are_there_when_they_are_followed() {
    let mut rig = Rig::new(Settings {
        files: Files::Auto,
        ..Settings::DEFAULT
    });
    rig.system().start(5, 1, "web").files = vec!["/a".into(), "pipe:[3]".into()];
    rig.tick();
    let chart = rig.chart("app.site_fds_open");
    assert_eq!(
        (chart.value("files"), chart.value("pipes")),
        (Some(1), Some(1))
    );

    let mut rig = Rig::new(Settings {
        files: Files::No,
        ..Settings::DEFAULT
    });
    rig.system().start(5, 1, "web");
    rig.tick();
    assert!(rig.recorder.chart("app.site_fds_open").is_none());
}

// users have other numbers on Windows, and no groups
#[cfg(unix)]
#[test]
fn users_without_charts_are_counted() {
    let mut rig = Rig::new(Settings {
        users: false,
        ..Settings::DEFAULT
    });
    rig.system().start(5, 1, "web").status.user = 3_999_999_999;
    rig.tick();
    assert!(rig.recorder.chart("user.3999999999_processes").is_none());
    let targets = rig.chart("netdata.apps_targets");
    assert_eq!(targets.value("user"), Some(1));
    assert_eq!(targets.value("usergroup"), Some(1));
}
