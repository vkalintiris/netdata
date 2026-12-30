// SPDX-License-Identifier: GPL-3.0-or-later
use std::{
    ffi::{OsStr, OsString},
    path::{Path, PathBuf},
    process::Command,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering::Relaxed},
    },
};

use crate::{
    ChartDef, DynTable, Interfaces, ModuleDef, NetworkInterfaces, Options, Section, Stop, Table,
    Toggle, Worker,
    charts::Origin,
    file,
    functions::Published,
    modules::{cgroups, diskspace, diskstats},
    schedule::Threads,
};

/// What all modules share.
pub struct Setup {
    pub options: Arc<dyn Options>,
    /// Where the `/` of the host is, when the daemon runs in a container; empty otherwise.
    pub host_prefix: PathBuf,
    /// Seconds between samples of the host.
    pub update_every: u32,
    /// The files of `/proc` come from lxcfs.
    pub in_lxc: bool,
    /// The label `_virtualization` of the host; empty when it has none. `/sys/devices/pci` looks at root ports by default
    /// only on `none`.
    pub virtualization: String,
    /// The variables of every program that the daemon starts.
    pub child_environment: Arc<[(String, OsString)]>,
    pub shared: Shared,
    pub(crate) threads: Threads,
}

/// What one module offers to another.
#[derive(Default)]
pub struct Shared {
    /// Network interfaces that belong to containers: written by cgroups, read by `/proc/net/dev`.
    pub interfaces: Interfaces,
    /// The cgroups of the host, as the last scan of the cgroups module found them.
    pub cgroups: crate::modules::cgroups::Registry,
    /// The rows of the Function `network-interfaces`: written by `/proc/net/dev`.
    pub network_interfaces: NetworkInterfaces,
    /// Bytes of the cache of ZFS that it gives back under pressure: written by its module, read by `/proc/meminfo`.
    pub zfs_shrinkable: Number,
    /// The rows of the Functions `containers-vms` and `systemd-services`: written by the cgroups module.
    pub(crate) cgroup_rows: Published<cgroups::Row>,
    /// The disks and the mount points of the Functions `block-devices` and `mount-points`.
    pub(crate) block_devices: Published<diskstats::Source>,
    pub(crate) mount_points: Published<diskspace::Source>,
}

/// A number that one module writes and others read. Zero at the start.
#[derive(Default)]
pub struct Number(AtomicU64);

impl Number {
    pub fn set(&self, value: u64) {
        self.0.store(value, Relaxed);
    }
    pub fn get(&self) -> u64 {
        self.0.load(Relaxed)
    }
}

impl Setup {
    /// Of this host.
    pub fn new(
        options: Arc<dyn Options>,
        host_prefix: PathBuf,
        update_every: u32,
        virtualization: String,
        child_environment: Arc<[(String, OsString)]>,
    ) -> Arc<Self> {
        let mounts = file::read_once(Path::new("/proc/self/mounts")).unwrap_or_default();
        let is_lxcfs = |line| {
            file::Separators::SPACE
                .first::<2>(line)
                .is_some_and(|[source, point]| source == "lxcfs" && point.starts_with("/proc"))
        };
        let mut setup = Self::bare(
            options,
            host_prefix,
            update_every,
            mounts.lines().any(is_lxcfs),
        );
        setup.virtualization = virtualization;
        setup.child_environment = child_environment;
        Arc::new(setup)
    }
    /// Reads nothing from the host, for tests: of no known virtualization, and without variables for programs.
    pub fn with_lxc(
        options: Arc<dyn Options>,
        host_prefix: PathBuf,
        update_every: u32,
        in_lxc: bool,
    ) -> Arc<Self> {
        Arc::new(Self::bare(options, host_prefix, update_every, in_lxc))
    }
    fn bare(
        options: Arc<dyn Options>,
        host_prefix: PathBuf,
        update_every: u32,
        in_lxc: bool,
    ) -> Self {
        Self {
            options,
            host_prefix,
            update_every: update_every.max(1),
            in_lxc,
            virtualization: String::new(),
            child_environment: Arc::default(),
            shared: Shared::default(),
            threads: Threads::default(),
        }
    }
    pub fn env(self: &Arc<Self>, module: &ModuleDef) -> Env {
        Env {
            setup: self.clone(),
            module: *module,
        }
    }
}

/// What a module gets when it starts. It may keep a clone.
#[derive(Clone)]
pub struct Env {
    pub setup: Arc<Setup>,
    module: ModuleDef,
}

impl Env {
    /// The section of the module, as `[plugin:proc:/proc/loadavg]`.
    pub fn options(&self) -> Section {
        self.section(&self.module.section())
    }
    pub fn section(&self, name: &str) -> Section {
        Section::new(self.setup.options.clone(), name)
    }

    /// A helper program, with the environment that all children of the daemon get.
    pub fn command(&self, program: impl AsRef<OsStr>) -> Command {
        let mut command = Command::new(program);
        let variables = self.setup.child_environment.iter();
        command.envs(variables.map(|(name, value)| (name, value)));
        command
    }

    /// Where a file of the host is seen from here.
    pub fn host_path(&self, path: &str) -> PathBuf {
        let prefix = &self.setup.host_prefix;
        if prefix.as_os_str().is_empty() {
            path.into()
        } else {
            prefix.join(path.trim_start_matches('/'))
        }
    }
    /// The same, unless the option says otherwise: `env.path("filename to monitor", "/proc/loadavg")`.
    pub fn path(&self, option: &str, default: &str) -> PathBuf {
        self.options().path(option, &self.host_path(default))
    }

    /// Reads the options of the table from the section of the module.
    pub fn table<S>(&self, defs: &'static [ChartDef<S>]) -> Table<S> {
        self.table_with(defs, |_, default| default)
    }
    /// For options whose default depends on the host: `default` gets the name of the option and the default of the table.
    pub fn table_with<S>(
        &self,
        defs: &'static [ChartDef<S>],
        default: impl Fn(&str, Toggle) -> Toggle,
    ) -> Table<S> {
        Table::new(defs, self.origin(), &self.options(), default)
    }
    pub fn dynamic(&self, def: &'static ChartDef<()>) -> DynTable {
        DynTable::new(self.table(std::slice::from_ref(def)))
    }
    fn origin(&self) -> Origin {
        Origin {
            plugin: self.module.plugin,
            module: self.module.module,
        }
    }

    /// The modules must stop.
    pub fn stop(&self) -> &Stop {
        &self.setup.threads.stop
    }
    /// A thread beside the module, for what may wait: slow mounts, helpers, servers. It ends with the collectors, so it must
    /// return when [`Worker::next`] says None or the [`Stop`] is set.
    pub fn spawn(&self, name: &str, body: impl FnOnce(&Worker) + Send + 'static) {
        self.setup.threads.spawn(name, &self.module, Box::new(body));
    }
}
