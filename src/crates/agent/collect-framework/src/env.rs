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
    ChartDef, DynTable, Ending, ModuleDef, Options, Section, Stop, Table, Toggle, Worker,
    charts::Origin, schedule::Threads,
};

/// What all modules of a program have in common. `X` is what they share with each other and with its Functions; programs
/// with one module and no Function have nothing there.
pub struct Setup<X = ()> {
    pub options: Arc<dyn Options>,
    /// Where the `/` of the host is, when the program runs in a container; empty otherwise.
    pub host_prefix: PathBuf,
    /// Seconds between samples of the host.
    pub update_every: u32,
    /// The variables of every program that the modules start, above those of this process.
    pub child_environment: Arc<[(String, OsString)]>,
    pub shared: X,
    pub(crate) threads: Threads,
}

/// A `u64` that one module writes and others read. Zero at the start.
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

/// Where a file of the host is seen from here. An empty prefix is the host itself.
pub fn host_path(prefix: &Path, path: &str) -> PathBuf {
    if prefix.as_os_str().is_empty() {
        path.into()
    } else {
        prefix.join(path.trim_start_matches('/'))
    }
}

impl<X> Setup<X> {
    /// The whole program ends, as with [`Failure::End`](crate::Failure::End). The first reason counts. The modules may be
    /// called once more before the end.
    pub fn end_program(&self, ending: Ending) {
        self.threads.end(ending);
    }
    /// `stop` ends the modules when somebody sets it.
    pub fn new(
        options: Arc<dyn Options>,
        host_prefix: PathBuf,
        update_every: u32,
        child_environment: Arc<[(String, OsString)]>,
        shared: X,
        stop: Arc<Stop>,
    ) -> Arc<Self> {
        Arc::new(Self {
            options,
            host_prefix,
            update_every: update_every.max(1),
            child_environment,
            shared,
            threads: Threads::new(stop),
        })
    }
    /// With nothing shared yet and no variables for programs, for tests and for tables outside of modules.
    pub fn bare(options: Arc<dyn Options>, host_prefix: PathBuf, update_every: u32) -> Arc<Self>
    where
        X: Default,
    {
        Self::new(
            options,
            host_prefix,
            update_every,
            Arc::default(),
            X::default(),
            Arc::default(),
        )
    }
    pub fn env(self: &Arc<Self>, module: &ModuleDef<X>) -> Env<X> {
        Env {
            setup: self.clone(),
            module: *module,
        }
    }
}

/// What a module gets when it starts. It may keep a clone.
pub struct Env<X = ()> {
    pub setup: Arc<Setup<X>>,
    module: ModuleDef<X>,
}

impl<X> Clone for Env<X> {
    fn clone(&self) -> Self {
        Self {
            setup: self.setup.clone(),
            module: self.module,
        }
    }
}

impl<X> Env<X> {
    /// What the modules and the Functions of the program share.
    pub fn shared(&self) -> &X {
        &self.setup.shared
    }

    /// The section of the module, as `[plugin:proc:/proc/loadavg]`.
    pub fn options(&self) -> Section {
        self.section(&self.module.section())
    }
    pub fn section(&self, name: &str) -> Section {
        Section::new(self.setup.options.clone(), name)
    }

    /// A helper program, with the environment that all children get.
    pub fn command(&self, program: impl AsRef<OsStr>) -> Command {
        let mut command = Command::new(program);
        let variables = self.setup.child_environment.iter();
        command.envs(variables.map(|(name, value)| (name, value)));
        command
    }

    /// Where a file of the host is seen from here.
    pub fn host_path(&self, path: &str) -> PathBuf {
        host_path(&self.setup.host_prefix, path)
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
    pub fn stop(&self) -> &Arc<Stop> {
        &self.setup.threads.stop
    }
    /// [`Failure::End`](crate::Failure::End), for a thread that has no result to return.
    pub fn end_program(&self, ending: Ending) {
        self.setup.end_program(ending);
    }
    /// A thread beside the module, for what may wait: slow mounts, helpers, servers. It ends with the collectors, so it must
    /// return when [`Worker::next`] says None or the [`Stop`] is set. When it hangs, the module does not count as stuck: one
    /// that depends on it watches the age of its results, and calls [`Env::end_program`].
    pub fn spawn(&self, name: &str, body: impl FnOnce(&Worker) + Send + 'static) {
        self.setup
            .threads
            .spawn(name, &self.module, true, Box::new(body));
    }
}
