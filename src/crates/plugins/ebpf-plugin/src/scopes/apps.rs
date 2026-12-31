// SPDX-License-Identifier: GPL-3.0-or-later
//! The applications that processes belong to, by `apps_groups.conf`. One module reads `/proc` for all others. It has a thread of its own,
//! because reading the arguments of a process can wait for as long as that process likes.

use std::{
    fs,
    os::unix::ffi::OsStrExt as _,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, PoisonError},
};

use app_groups::{AppGroups, Identity, line};
use nd_plugin::{Cx, Env, Failure, Module, ModuleDef, Start};
use nd_text::sanitize::fix_chart_name;
use rustc_hash::FxHashMap;

use crate::Shared;

/// Seconds between two readings.
const EVERY: u32 = 10;

pub const MODULE: ModuleDef<Shared> = ModuleDef {
    thread: "APPS",
    ..ModuleDef::new("ebpf.plugin", "apps", Start::Module(start))
};

/// The place of an application in [`Apps::all`].
pub type AppId = usize;

#[derive(Debug, PartialEq, Eq)]
pub struct App {
    pub name: Box<str>,
    /// As in the ids of its charts.
    pub id: Box<str>,
}

pub struct Apps {
    pub all: Vec<App>,
    groups: AppGroups,
    /// For each group of the file.
    app_of_group: Vec<AppId>,
    /// For the processes that no line of the file names.
    other: AppId,
    proc: PathBuf,
    processes: Mutex<Arc<Processes>>,
}

/// The processes that ran at the last reading.
#[derive(Debug, Default)]
pub struct Processes {
    all: FxHashMap<u32, Process>,
}

#[derive(Clone, Debug)]
struct Process {
    name: Box<[u8]>,
    app: AppId,
}

impl Processes {
    pub fn app_of(&self, process: u32) -> Option<AppId> {
        self.all.get(&process).map(|process| process.app)
    }
    pub fn count(&self) -> usize {
        self.all.len()
    }
    /// The applications of all, many times.
    pub fn apps(&self) -> impl Iterator<Item = AppId> {
        self.all.values().map(|process| process.app)
    }
}

impl Apps {
    pub fn new(groups: AppGroups, proc: PathBuf) -> Self {
        let mut all = Vec::new();
        // names that differ only in signs that no id can have are one application
        let mut add = |name: &str| {
            let app = App::new(name);
            let known = all.iter().position(|known: &App| known.id == app.id);
            known.unwrap_or_else(|| {
                all.push(app);
                all.len() - 1
            })
        };
        let app_of_group = groups.names.iter().map(|name| add(name)).collect();
        let other = add("other");
        Self {
            all,
            groups,
            app_of_group,
            other,
            proc,
            processes: Mutex::default(),
        }
    }

    pub fn processes(&self) -> Arc<Processes> {
        let processes = self.processes.lock();
        processes.unwrap_or_else(PoisonError::into_inner).clone()
    }

    /// Reads `/proc`. A process that ends meanwhile has no files any more and is left out.
    pub fn refresh(&self) -> Result<(), Failure> {
        let before = self.processes();
        let mut all = FxHashMap::default();
        for entry in fs::read_dir(&self.proc)?.flatten() {
            let id = entry
                .file_name()
                .to_str()
                .and_then(|name| name.parse().ok());
            let Some(id) = id else { continue };
            let directory = self.proc.join(entry.file_name());
            let Ok(name) = fs::read(directory.join("comm")) else {
                continue;
            };
            let name = name.trim_ascii_end();
            // the same process with the same name stays where it is
            let known = before.all.get(&id).filter(|known| *known.name == *name);
            let process = known.cloned().unwrap_or_else(|| Process {
                name: name.into(),
                app: self.app_by(name, &command_line(&directory)),
            });
            all.insert(id, process);
        }
        let mut processes = self
            .processes
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        *processes = Arc::new(Processes { all });
        Ok(())
    }

    fn app_by(&self, name: &[u8], command_line: &[u8]) -> AppId {
        let is_file = |path: &[u8]| Path::new(std::ffi::OsStr::from_bytes(path)).is_file();
        let interpreters = &self.groups.interpreters;
        let process = Identity::new(name, command_line, interpreters, is_file);
        let group = self.groups.of(&process);
        group
            .and_then(|group| self.app_of_group.get(group).copied())
            .unwrap_or(self.other)
    }

    /// The application of something that is not in the list of processes: a thread belongs to its process; for a process that began and
    /// ended between two readings there is only the name that the kernel kept.
    pub fn of_other(&self, id: u32, name: &[u8]) -> AppId {
        process_of_thread(&self.proc, id)
            .and_then(|process| self.processes().app_of(process))
            .unwrap_or_else(|| self.app_by(name, b""))
    }

    /// Also for threads.
    pub fn is_running(&self, id: u32) -> bool {
        self.proc.join(id.to_string()).exists()
    }
}

impl App {
    fn new(name: &str) -> Self {
        let id = fix_chart_name(name);
        Self {
            name: name.into(),
            id: String::from_utf8_lossy(&id).replace('.', "_").into(),
        }
    }
}

fn command_line(process: &Path) -> Box<[u8]> {
    line(fs::read(process.join("cmdline")).unwrap_or_default().into())
}

/// `/proc` shows the directories of threads when it is asked for them by number, but does not list them.
fn process_of_thread(proc: &Path, thread: u32) -> Option<u32> {
    let status = fs::read_to_string(proc.join(thread.to_string()).join("status")).ok()?;
    let mut lines = status.lines();
    lines.find_map(|line| line.strip_prefix("Tgid:")?.trim().parse().ok())
}

struct Reading {
    env: Env<Shared>,
}

fn start(env: &Env<Shared>) -> Result<Box<dyn Module>, Failure> {
    // the others start with processes that are known
    env.shared().apps.refresh()?;
    Ok(Box::new(Reading { env: env.clone() }))
}

impl Module for Reading {
    fn every(&self) -> u32 {
        EVERY
    }
    fn collect(&mut self, _: &Cx<'_>) -> Result<(), Failure> {
        self.env.shared().apps.refresh()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn process(proc: &Path, id: u32, name: &str, command_line: &str) {
        let directory = proc.join(id.to_string());
        fs::create_dir_all(&directory).unwrap();
        fs::write(directory.join("comm"), format!("{name}\n")).unwrap();
        fs::write(directory.join("cmdline"), command_line).unwrap();
        fs::write(directory.join("status"), format!("Name: x\nTgid:\t{id}\n")).unwrap();
    }

    fn name(apps: &Apps, id: Option<AppId>) -> &str {
        id.map_or("", |id| &apps.all[id].name)
    }

    #[test]
    fn processes_and_threads_and_those_that_are_gone() {
        let proc = tempfile::tempdir().unwrap();
        process(proc.path(), 10, "sqld", "sqld\0--big");
        process(proc.path(), 11, "java", "java\0-jar\0kafka.jar");
        process(proc.path(), 12, "unknown", "");
        fs::create_dir(proc.path().join("20")).unwrap();
        fs::write(proc.path().join("20/status"), "Tgid:\t10\n").unwrap();
        let groups = AppGroups::parse("sql.db: sqld\nkafka: *kafka*\nidle: nothing\n");
        let apps = Apps::new(groups, proc.path().into());
        let of = |id| name(&apps, apps.processes().app_of(id));

        apps.refresh().unwrap();
        assert_eq!([of(10), of(11), of(12)], ["sql.db", "kafka", "other"]);
        assert_eq!(apps.processes().app_of(20), None);
        assert_eq!(name(&apps, Some(apps.of_other(20, b"worker"))), "sql.db");
        assert_eq!(name(&apps, Some(apps.of_other(999, b"sqld"))), "sql.db");

        // a new program in the same process; and one that ended
        process(proc.path(), 12, "sqld", "sqld");
        fs::remove_dir_all(proc.path().join("11")).unwrap();
        apps.refresh().unwrap();
        assert_eq!([of(12), of(11)], ["sql.db", ""]);
        assert!(apps.is_running(12) && !apps.is_running(11));
        assert_eq!(apps.processes().count(), 2);
    }

    #[test]
    fn names_with_the_same_id_are_one() {
        let groups = AppGroups::parse("a.b: one\na_b: two\nother: three\n");
        let apps = Apps::new(groups, PathBuf::new());
        assert_eq!(apps.all.len(), 2);
        assert_eq!(apps.app_by(b"two", b""), apps.app_by(b"one", b""));
        assert_eq!(apps.app_by(b"three", b""), apps.app_by(b"else", b""));
    }
}
