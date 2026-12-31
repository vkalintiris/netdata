// SPDX-License-Identifier: GPL-3.0-or-later
//! Java virtual machines. All about them is in the library `apps-jvm`; here it gets its processes, and its charts go out.

use std::{collections::HashMap, io, time::Duration};

use apps_jvm::{Container, Monitor, Options, Parent, ReaderProgram, Report, Table};
use nd_plugin::{
    Algorithm, Answer, Call, ChartSink, ChartSpec, ChartType, Cx, DimensionSpec, Function, Label,
    Plugin,
};
use rustc_hash::FxHashMap;

use crate::{
    aside::Reply,
    cgroups::{Cgroups, describe::describe},
    process::Process,
    scan::{Arguments, Scanner, arguments_of},
    system::{State, System},
};

pub struct Jvm {
    monitor: Monitor,
    details: AllDetails,
    /// By id.
    charts: HashMap<String, Box<dyn ChartSink>>,
}

impl Jvm {
    /// None unless the user wants it and the system can do it.
    ///
    /// Nor when the real user of the plugin is root, as under a daemon that runs as root; then the Function is not offered
    /// either. What a virtual machine tells about itself is written by its user, so the program that reads it first gives up
    /// all rights by becoming the real user. As root it would keep them.
    pub fn start(plugin: &Plugin) -> Option<Self> {
        let setting = plugin.environment.get("NETDATA_APPS_JVM");
        let prefix = plugin.host_prefix.to_string_lossy();
        if !apps_jvm::enabled_by(setting, &prefix) {
            return None;
        }
        let interval = Duration::from_secs(plugin.update_every.into());
        Self::with(interval)
            .inspect_err(|error| tracing::error!("Java virtual machines are not watched: {error}"))
            .ok()
    }

    fn with(interval: Duration) -> io::Result<Self> {
        let options = Options {
            interval,
            proc_root: "/proc".into(),
            reader: ReaderProgram::beside_this_program()?,
        };
        Ok(Self {
            monitor: Monitor::new(options).map_err(io::Error::other)?,
            details: AllDetails::default(),
            charts: HashMap::new(),
        })
    }

    pub fn table(&self) -> Table {
        self.monitor.table()
    }

    /// Once after each scan.
    pub fn update(&mut self, cx: &Cx<'_>, system: &mut impl System, scanner: &Scanner) {
        self.details.update(system, scanner);
        let processes: Vec<_> = java(scanner)
            .map(|process| self.details.view(scanner, process))
            .collect();
        let report = self.monitor.collect(&processes, true);
        show(&mut self.charts, cx, &report);
    }
}

fn java(scanner: &Scanner) -> impl Iterator<Item = &Process> {
    let is_java = |process: &&Process| *process.identity.command == *apps_jvm::COMMAND.as_bytes();
    scanner.table.iter().filter(is_java)
}

/// What only this module needs of a process. It is read once.
#[derive(Default)]
struct Details {
    started: u64,
    command: String,
    arguments: Box<[u8]>,
    namespace_ids: Vec<u32>,
    /// There is no more to read.
    complete: bool,
}

/// Those of Java and their parents.
#[derive(Default)]
struct AllDetails {
    by_process: FxHashMap<u32, Details>,
    /// None before the first of Java.
    arguments: Option<Arguments>,
}

impl AllDetails {
    fn update(&mut self, system: &mut impl System, scanner: &Scanner) {
        let mut before = std::mem::take(&mut self.by_process);
        let mut new: Vec<&Process> = Vec::new();
        for process in java(scanner) {
            let parent = scanner.table.parent_of(process);
            for process in parent.into_iter().chain([process]) {
                match before.remove(&process.id) {
                    Some(known) if known.is_of(process) => {
                        self.by_process.insert(process.id, known);
                    }
                    _ if self.by_process.contains_key(&process.id) => {}
                    _ => new.push(process),
                }
            }
        }
        // many can have the same parent
        new.sort_unstable_by_key(|process| process.id);
        new.dedup_by_key(|process| process.id);
        if new.is_empty() {
            return;
        }

        let (mute, asked): (Vec<_>, Vec<_>) = new.into_iter().partition(|process| process.mute);
        let arguments = &mut self.arguments;
        let arguments = arguments.get_or_insert_with(|| arguments_of(system));
        arguments.begin_round();
        let questions = asked.iter().map(|process| (process.user, process.id));
        let replies = arguments.ask(questions.collect());
        let silent = mute.into_iter().map(|process| (process, Reply::Silent));
        for (process, reply) in asked.into_iter().zip(replies).chain(silent) {
            let details = Details::new(system, process, reply);
            self.by_process.insert(process.id, details);
        }
    }

    fn view<'a>(&'a self, scanner: &'a Scanner, process: &'a Process) -> apps_jvm::Process<'a> {
        let details = self.by_process.get(&process.id);
        let parent = scanner.table.parent_of(process).and_then(|parent| {
            let details = self.by_process.get(&parent.id)?;
            Some(Parent {
                pid: parent.id,
                start_ticks: parent.started,
                command: &details.command,
                cgroup: cgroup(parent),
                namespace_pids: &details.namespace_ids,
            })
        });
        apps_jvm::Process {
            pid: process.id,
            ppid: process.parent_id,
            start_ticks: process.started,
            uid: process.user,
            state: match process.state {
                State::Running => 'R',
                State::Sleeping => 'S',
                State::Blocked => 'D',
                State::Zombie => 'Z',
                State::Stopped => 'T',
                State::Other => 't',
            },
            command: apps_jvm::COMMAND,
            cgroup: cgroup(process),
            rss_bytes: Some(process.memory.resident),
            parent,
            command_line: details.map_or(&[], |details| &details.arguments),
            namespace_pids: details.map_or(&[], |details| &details.namespace_ids),
            container: Some(container(&scanner.cgroups, process)),
        }
    }
}

impl Details {
    fn new(
        system: &mut impl System,
        process: &Process,
        arguments: Reply<io::Result<Box<[u8]>>>,
    ) -> Self {
        let namespace_ids = system.namespace_ids(process.id);
        // another process can have the id by now; then these are read again in the next scan
        let same = system
            .stat(process.id)
            .is_ok_and(|stat| stat.started == process.started);
        let silent = matches!(arguments, Reply::Silent);
        let arguments = match arguments {
            Reply::Answer(Ok(arguments)) if same => arguments,
            _ => Box::default(),
        };
        Self {
            started: if same { process.started } else { 0 },
            command: String::from_utf8_lossy(&process.identity.command).into_owned(),
            complete: silent || !arguments.is_empty(),
            arguments,
            namespace_ids: namespace_ids.ok().filter(|_| same).unwrap_or_default(),
        }
    }

    /// Also a program that takes the place of another one has arguments of its own.
    fn is_of(&self, process: &Process) -> bool {
        self.started == process.started
            && self.command.as_bytes() == &*process.identity.command
            && self.complete
    }
}

fn cgroup(process: &Process) -> &str {
    process.cgroup.as_deref().unwrap_or_default()
}

fn container<'a>(cgroups: &'a Cgroups, process: &'a Process) -> Container<'a> {
    let description = describe(cgroups, process.cgroup.as_deref(), process.name());
    Container {
        name: description.rules.container,
        image: description.rules.image,
    }
}

fn show(charts: &mut HashMap<String, Box<dyn ChartSink>>, cx: &Cx<'_>, report: &Report) {
    for chart in &report.charts {
        let id = chart.id();
        if chart.obsolete {
            if let Some(chart) = charts.remove(&id) {
                chart.obsolete();
            }
            continue;
        }
        if chart.define || !charts.contains_key(&id) {
            define(charts, cx, &id, chart);
        }
        if chart.values.is_empty() {
            continue;
        }
        let value = |name| {
            let value = chart.values.iter().find(|(known, _)| *known == name);
            value.and_then(|(_, value)| i64::try_from(*value).ok())
        };
        let dimensions = chart.def.dimensions.iter();
        let values: Vec<Option<i64>> = dimensions.map(|one| value(one.name)).collect();
        // one that was removed is made again next time
        if let Some(known) = charts.get_mut(&id)
            && known.update(&values).is_err()
        {
            charts.remove(&id);
        }
    }
}

fn define(
    charts: &mut HashMap<String, Box<dyn ChartSink>>,
    cx: &Cx<'_>,
    id: &str,
    chart: &apps_jvm::Chart,
) {
    let label = |(name, value): &(&str, String)| Label {
        name: (*name).into(),
        value: value.clone(),
        kubernetes: false,
    };
    let labels: Vec<Label> = chart.labels.iter().map(label).collect();
    let def = chart.def;
    let (type_id, rest) = id.split_once('.').unwrap_or((apps_jvm::MODULE, id));
    let spec = ChartSpec {
        type_id,
        id: rest,
        name: "",
        context: def.context,
        family: def.family,
        title: def.title,
        units: def.units,
        plugin: "apps.plugin",
        module: apps_jvm::MODULE,
        priority: i32::try_from(def.priority).unwrap_or(i32::MAX),
        kind: ChartType::Line,
        update_every: 0,
        labels: &labels,
    };
    if let Some(known) = charts.get_mut(id) {
        known.describe(&spec);
        return;
    }
    let mut new = cx.sink.chart(&spec);
    for dimension in def.dimensions {
        new.add_dimension(&DimensionSpec {
            id: dimension.name,
            name: "",
            algorithm: if dimension.incremental {
                Algorithm::Incremental
            } else {
                Algorithm::Absolute
            },
            multiplier: 1,
            divisor: i32::try_from(dimension.divisor).unwrap_or(i32::MAX),
            hidden: false,
        });
    }
    charts.insert(id.into(), new);
}

/// The Function `jvm`, which answers from the last collection.
pub fn function(table: Table) -> Function {
    let answer = move |call: &Call| {
        let mut words = vec![&*call.name];
        words.extend(call.arguments.iter().map(|word| &**word));
        let reply = table.answer(&words.join(" "), call.access, call.payload.is_some());
        Answer {
            status: reply.status,
            expires: reply.expires,
            ..Answer::json(reply.body, 0)
        }
    };
    Function::new(apps_jvm::FUNCTION_NAME, apps_jvm::FUNCTION_HELP, answer)
        .access(apps_jvm::function_access())
        .priority(apps_jvm::FUNCTION_PRIORITY)
}

#[cfg(test)]
mod tests {
    use app_groups::AppGroups;

    use super::*;
    use crate::system::fake::Fake;

    #[test]
    fn what_never_changes_is_read_once() {
        let mut system = Fake::default();
        system.start(1, 0, "init");
        system.start(5, 1, "java").command_line = "java\0-jar\0shop.jar\0".into();
        system.start(6, 1, "other");
        let groups = AppGroups::parse("");
        let mut scanner = Scanner::new(None);
        let mut details = AllDetails::default();
        for _ in 0..3 {
            scanner.scan(&mut system, &groups).unwrap();
            details.update(&mut system, &scanner);
        }
        assert_eq!(system.asked_ids, [1, 5]);
        let found: Vec<_> = java(&scanner).collect();
        assert_eq!(found.len(), 1);
        let view = details.view(&scanner, found[0]);
        assert_eq!(view.command_line, b"java\0-jar\0shop.jar\0");
        assert_eq!(view.namespace_pids, [5, 1]);
        assert_eq!(view.parent.map(|parent| parent.command), Some("init"));

        // one that does not answer is not asked again
        system.start(7, 1, "java").silent = true;
        for _ in 0..3 {
            scanner.scan(&mut system, &groups).unwrap();
            details.update(&mut system, &scanner);
        }
        assert_eq!(system.asked_ids, [1, 5, 7]);

        // another process with the same id
        system.at(5).started = 9;
        scanner.scan(&mut system, &groups).unwrap();
        details.update(&mut system, &scanner);
        assert_eq!(system.asked_ids, [1, 5, 7, 5]);
    }
}
