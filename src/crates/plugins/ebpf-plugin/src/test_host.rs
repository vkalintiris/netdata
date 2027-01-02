// SPDX-License-Identifier: GPL-3.0-or-later
//! A host for tests of modules: processes in a directory, cgroups, settings, and a recorder for the charts.

use std::{fs, path::Path, sync::Arc};

use app_groups::AppGroups;
use nd_config::Config;
use nd_plugin::{Cx, Env, Failure, MemoryOptions, Module, ModuleDef, Rig, Setup, Start, Stop};
use tempfile::TempDir;

use crate::{
    Active, Shared,
    config::{Format, Settings},
    core::Way,
    counters::ProcessLevel,
    kernel::Kernel,
    programs::Programs,
    scopes::{
        apps::Apps,
        cgroups::{Cgroup, Cgroups, Known},
    },
};

pub struct TestHost {
    directory: TempDir,
    setup: Arc<Setup<Shared>>,
    module: ModuleDef<Shared>,
}

/// For a module that is on, with charts for applications and cgroups.
pub fn settings() -> Settings {
    Settings {
        every: 10,
        errors: false,
        apps: true,
        cgroups: true,
        processes: 1000,
        level: ProcessLevel::RealParent,
        format: Format::Any,
        way: Way::Trampoline,
        own: Config::new(),
    }
}

/// Stands for a module that did not start.
pub struct Nothing;

impl Module for Nothing {
    fn collect(&mut self, _: &Cx<'_>) -> Result<(), Failure> {
        Ok(())
    }
}

/// A process below `proc`, as far as one is read there.
pub fn write_process(proc: &Path, id: u32, name: &str, command_line: &str) {
    let directory = proc.join(id.to_string());
    fs::create_dir_all(&directory).unwrap();
    fs::write(directory.join("comm"), format!("{name}\n")).unwrap();
    fs::write(directory.join("cmdline"), command_line).unwrap();
    fs::write(directory.join("status"), format!("Tgid:\t{id}\n")).unwrap();
}

/// The start of a module that no test starts by itself.
fn never<T>(_: &Env<T>) -> Result<Box<dyn Module>, Failure> {
    Err(Failure::disable("the test starts it"))
}

impl TestHost {
    /// `groups` is an `apps_groups.conf`.
    pub fn new(module: &'static str, settings: Settings, groups: &str) -> Self {
        let directory = tempfile::tempdir().unwrap();
        let shared = Shared {
            programs: Programs::new(
                Kernel::parse("6.12.0").unwrap(),
                "/nowhere".into(),
                "/nowhere".into(),
            ),
            modules: vec![Active::new(module, settings)],
            apps: Apps::new(AppGroups::parse(groups), directory.path().into()),
            cgroups: Cgroups::default(),
            service: None,
            internals_monitoring: true,
        };
        let options = MemoryOptions::new([]);
        let stop = Arc::new(Stop::default());
        let setup = Setup::new(options, "".into(), 1, Arc::default(), shared, stop);
        Self {
            directory,
            setup,
            module: ModuleDef::new("ebpf.plugin", module, Start::Module(never)),
        }
    }

    pub fn shared(&self) -> &Shared {
        &self.setup.shared
    }

    fn proc(&self) -> &Path {
        self.directory.path()
    }

    /// A process runs from now on.
    pub fn begin(&self, id: u32, name: &str) {
        write_process(self.proc(), id, name, name);
        self.shared().apps.refresh().unwrap();
    }

    pub fn end(&self, id: u32) {
        fs::remove_dir_all(self.proc().join(id.to_string())).unwrap();
        self.shared().apps.refresh().unwrap();
    }

    /// The daemon knows these cgroups now, by the types of their charts, with their processes.
    pub fn set_cgroups(&self, cgroups: &[(&str, &[u32])]) {
        let known = cgroups.iter().map(|(name, processes)| {
            let list = self.proc().join(format!("{name}.procs"));
            let lines: String = processes.iter().map(|id| format!("{id}\n")).collect();
            fs::write(&list, lines).unwrap();
            let cgroup = Cgroup {
                name: (*name).into(),
                is_service: name.starts_with("systemd_"),
            };
            (cgroup, list)
        });
        self.shared().cgroups.set(Known::new(known));
    }

    /// Runs a module that `start` makes.
    pub fn rig(&self, start: impl FnOnce(&Env<Shared>) -> Result<Box<dyn Module>, Failure>) -> Rig {
        // a `Rig` is without the shared state, so `start` gets the environment that has it
        let bare = ModuleDef::new("ebpf.plugin", self.module.name, Start::Module(never));
        let env = self.setup.env(&self.module);
        Rig::start_with(&bare, self.proc(), [], |_| start(&env)).unwrap()
    }
}
