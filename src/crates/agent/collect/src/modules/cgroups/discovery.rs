// SPDX-License-Identifier: GPL-3.0-or-later
//! The life of cgroups: found, waiting for a name, enabled or not, and gone.

use std::{
    collections::HashSet,
    sync::Arc,
    time::{Duration, Instant},
};

use indexmap::IndexMap;
use nd_text::sanitize;

use crate::{ContainerInterface, Env, file};

use super::{
    config::{self, Config},
    helpers::{self, NameAnswer},
    labels::{self, Resolved},
    orchestrator,
    record::{Cgroup, Disabled, Hierarchy, Orchestrator, Reach, Snapshot, State, depth, directory},
    walk::{OpenErrors, walk},
};

/// A chart id of this length or more is refused, with the prefix of containers.
const CHART_ID_MAX: usize = 1200;
/// The longest name of a process that is compared.
const COMM_MAX: usize = 15;
/// How often it is said that there are too many.
const TOO_MANY_EVERY: Duration = Duration::from_secs(3600);

#[derive(Clone, Copy, PartialEq, Eq)]
enum Stage {
    New,
    /// Nothing is left to ask about its name.
    Settle,
    /// The helper of names is asked once a scan, this many times more.
    Naming(u8),
    Done,
}

struct Node {
    cgroup: Arc<Cgroup>,
    stage: Stage,
    /// The last walk found it.
    seen: bool,
}

/// Chart ids of the enabled cgroups, services apart from the others.
type Taken = HashSet<(bool, String)>;

fn key(cgroup: &Cgroup) -> (bool, String) {
    (cgroup.service, cgroup.chart_id.clone())
}

/// A name as an id of a chart: without the `/` in front.
fn as_id(name: &str) -> String {
    let name = if name.is_empty() { "/" } else { name };
    let name = name
        .strip_prefix('/')
        .filter(|rest| !rest.is_empty())
        .unwrap_or(name);
    String::from_utf8_lossy(&sanitize::fix_chart_name(name)).into_owned()
}

/// Dots part the type of a chart from its id, so there are none.
fn chart_id(name: &str) -> String {
    as_id(name).replace('.', "-")
}

/// The last part of the path without its extension.
fn service_name(id: &str) -> &str {
    let last = match id.rfind('/') {
        Some(at) if at > 0 => id.get(at + 1..).unwrap_or(id),
        _ => id,
    };
    match last.rfind('.') {
        Some(at) if at > 0 => last.get(..at).unwrap_or(last),
        _ => last,
    }
}

/// A container in a pod: `.../pod.../pod.../x`.
fn is_kubernetes_container(id: &str) -> bool {
    let after = id.rfind("pod").and_then(|at| id.get(at + 3..));
    id.matches("pod").count() >= 2
        && after
            .and_then(|rest| rest.split_once('/'))
            .is_some_and(|(_, last)| !last.is_empty())
}

/// What the first process of a container says about it.
#[derive(Debug, PartialEq, Eq)]
enum FirstProcess {
    /// The runtime is still starting it.
    Starting,
    /// It only holds the network of its pod.
    Pause,
    Other,
}

fn first_process(env: &Env, hierarchy: &Hierarchy, id: &str) -> FirstProcess {
    let read = |path: &std::path::Path| file::read_once(path).ok();
    let comm = || {
        if !is_kubernetes_container(id) {
            return None;
        }
        let procs = directory(hierarchy.main_base()?, id).join("cgroup.procs");
        let procs = read(&procs)?;
        let pid = procs.split_once('\n')?.0.split_whitespace().next()?;
        let comm = read(&env.host_path(&format!("/proc/{pid}/comm")))?;
        let line = comm
            .strip_suffix('\n')
            .filter(|line| !line.contains('\n'))?;
        let word = line.split_whitespace().next()?;
        Some(word.chars().take(COMM_MAX).collect::<String>())
    };
    match comm().as_deref() {
        Some("pause") => FirstProcess::Pause,
        Some("exe") => FirstProcess::Starting,
        Some(word) if word.starts_with("runc:[") || word.bytes().all(|c| c.is_ascii_digit()) => {
            FirstProcess::Starting
        }
        _ => FirstProcess::Other,
    }
}

/// The state of discovery. The thread of discovery owns one; tests call [`Self::scan`] themselves.
pub struct Discovery {
    env: Env,
    config: Config,
    in_kubernetes: bool,
    nodes: IndexMap<String, Node>,
    errors: OpenErrors,
    instances: u64,
    generation: u64,
    too_many_said: Option<Instant>,
}

impl Discovery {
    /// Reads the options and finds the mounts.
    pub fn new(env: &Env, in_kubernetes: bool) -> Self {
        let config = config::read(env);
        env.setup.shared.cgroups.set_reach(Reach {
            search: config.search.clone(),
            max_depth: config.max_depth,
            in_kubernetes,
        });
        Self {
            env: env.clone(),
            config,
            in_kubernetes,
            nodes: IndexMap::new(),
            errors: OpenErrors::default(),
            instances: 0,
            generation: 0,
            too_many_said: None,
        }
    }

    pub fn update_every(&self) -> u32 {
        self.config.update_every
    }
    /// Between two scans.
    pub fn scan_every(&self) -> Duration {
        Duration::from_secs(self.config.scan_every.into())
    }

    /// Looks at the tree, decides what it can about what it found, and publishes. A scan that asks helpers publishes on
    /// the way too, so that what is ready does not wait for the names of the others. The last publication is returned.
    pub fn scan(&mut self) -> Arc<Snapshot> {
        self.generation += 1;
        self.walk();
        self.process();
        self.remove_gone();
        let snapshot = self.found();
        self.env.setup.shared.cgroups.publish(snapshot.clone());
        snapshot
    }

    /// What the last walk found.
    fn found(&self) -> Arc<Snapshot> {
        Arc::new(Snapshot {
            generation: self.generation,
            hierarchy: self.config.hierarchy.clone(),
            in_kubernetes: self.in_kubernetes,
            cgroups: self
                .nodes
                .values()
                .filter(|node| node.seen)
                .map(|node| node.cgroup.clone())
                .collect(),
        })
    }

    fn walk(&mut self) {
        for node in self.nodes.values_mut() {
            node.seen = false;
        }
        let Self {
            config,
            nodes,
            errors,
            instances,
            too_many_said,
            ..
        } = self;
        let (max_cgroups, max_depth) = (config.max_cgroups, config.max_depth);
        let mut found = |id: &str| {
            if let Some(node) = nodes.get_mut(id) {
                node.seen = true;
                return;
            }
            if nodes.len() >= max_cgroups {
                if too_many_said.is_none_or(|at| at.elapsed() >= TOO_MANY_EVERY) {
                    *too_many_said = Some(Instant::now());
                    tracing::warn!("there are {max_cgroups} cgroups; no more are added");
                }
                return;
            }
            if max_depth > 0 && depth(id) > max_depth {
                tracing::debug!("'{id}' is deeper than {max_depth}");
                return;
            }
            *instances += 1;
            let cgroup = Cgroup {
                instance: *instances,
                id: id.to_owned(),
                name: id.to_owned(),
                chart_id: chart_id(id),
                ..Cgroup::default()
            };
            let node = Node {
                cgroup: Arc::new(cgroup),
                stage: Stage::New,
                seen: true,
            };
            nodes.insert(id.to_owned(), node);
        };
        // a base that cannot be opened is not tried again
        let mut walk_base = |base: &mut Option<std::path::PathBuf>, what: &str| {
            if let Some(path) = base
                && !walk(path, &config.search, errors, &mut found)
            {
                tracing::error!("no statistics of {what} from now on");
                *base = None;
            }
        };
        match &mut config.hierarchy {
            Hierarchy::Unified(base) => walk_base(base, "cgroups"),
            Hierarchy::Legacy {
                cpuacct,
                blkio,
                memory,
                ..
            } => {
                walk_base(cpuacct, "CPU");
                walk_base(blkio, "block devices");
                walk_base(memory, "memory");
            }
        }
    }

    fn process(&mut self) {
        let proxmox = self.env.host_path("/etc/pve").is_dir();
        let enabled = self
            .nodes
            .values()
            .filter(|n| n.seen && n.cgroup.is_enabled());
        let mut taken: Taken = enabled.map(|node| key(&node.cgroup)).collect();
        let mut unpublished = self.nodes.values().any(|node| !node.seen);

        // first what needs no helper
        let mut waiting = Vec::new();
        for at in 0..self.nodes.len() {
            let Some((mut cgroup, mut stage)) = self.unfinished(at) else {
                continue;
            };
            if stage == Stage::New {
                self.classify(&mut cgroup, &mut stage, proxmox);
            }
            // a container has a helper for its name, or for its interfaces
            if stage == Stage::Done || (stage == Stage::Settle && cgroup.service) {
                unpublished = true;
                self.advance(&mut cgroup, &mut stage, &mut taken);
            } else if stage != Stage::New {
                waiting.push(at);
            }
            self.keep(at, cgroup, stage);
        }
        // then the others, as their helpers answer. What is ready is published before each of them: a helper can take
        // minutes.
        for at in waiting {
            if self.env.stop().is_set() {
                return;
            }
            if unpublished {
                self.env.setup.shared.cgroups.publish_part(self.found());
                unpublished = false;
            }
            let Some((mut cgroup, mut stage)) = self.unfinished(at) else {
                continue;
            };
            self.advance(&mut cgroup, &mut stage, &mut taken);
            unpublished |= stage == Stage::Done;
            self.keep(at, cgroup, stage);
        }
    }

    fn unfinished(&self, at: usize) -> Option<(Arc<Cgroup>, Stage)> {
        let (_, node) = self.nodes.get_index(at)?;
        (node.seen && node.stage != Stage::Done).then(|| (node.cgroup.clone(), node.stage))
    }

    fn keep(&mut self, at: usize, cgroup: Arc<Cgroup>, stage: Stage) {
        if let Some((_, node)) = self.nodes.get_index_mut(at) {
            node.cgroup = cgroup;
            node.stage = stage;
        }
    }

    /// Tells what a new cgroup is, and whether a helper has to name it. It stays new while its runtime starts it.
    fn classify(&self, of: &mut Arc<Cgroup>, stage: &mut Stage, proxmox: bool) {
        let cgroup = Arc::make_mut(of);
        cgroup.orchestrator = match orchestrator::detect(&cgroup.id, proxmox) {
            Orchestrator::Unknown if self.config.services.matches(&cgroup.id) => {
                Orchestrator::Systemd
            }
            found => found,
        };
        if self.in_kubernetes {
            match first_process(&self.env, &self.config.hierarchy, &cgroup.id) {
                FirstProcess::Starting => return,
                FirstProcess::Pause => {
                    *stage = Stage::Done;
                    cgroup.state = State::Disabled(Disabled::Pause);
                    return;
                }
                FirstProcess::Other => {}
            }
        }
        *stage = Stage::Settle;
        if self.config.services.matches(&cgroup.id) {
            cgroup.service = true;
            cgroup.name = service_name(&cgroup.id).to_owned();
            cgroup.chart_id = chart_id(&cgroup.name);
        } else if self.config.name_script.is_some() && self.config.rename.matches(&cgroup.id) {
            // the API of Kubernetes may take a minute to know about a container
            let slow = self.in_kubernetes && is_kubernetes_container(&cgroup.id);
            *stage = Stage::Naming(if slow { 9 } else { 2 });
        }
    }

    /// Takes a classified cgroup as far as it can go in this scan.
    fn advance(&self, of: &mut Arc<Cgroup>, stage: &mut Stage, taken: &mut Taken) {
        if *stage == Stage::Done {
            return;
        }
        let mut ignored = false;
        if let Stage::Naming(left) = *stage {
            let Some(script) = &self.config.name_script else {
                return;
            };
            let left = left.saturating_sub(1);
            let id = &of.id;
            let answer = helpers::name(&self.helper_context(), script, id, &as_id(id));
            let record = match answer {
                NameAnswer::Stopped => return,
                NameAnswer::CannotRun(error) => {
                    tracing::error!("cannot run '{}': {error}", script.display());
                    return Self::refuse(of, stage, Disabled::Helper);
                }
                NameAnswer::Hung => {
                    tracing::error!("the name of '{id}' did not come; it keeps its id");
                    None
                }
                NameAnswer::Exited(Some(3), _) => {
                    return Self::refuse(of, stage, Disabled::Helper);
                }
                NameAnswer::Exited(Some(0), record) => record,
                NameAnswer::Exited(_, record) => {
                    if left > 0 {
                        *stage = Stage::Naming(left);
                        return;
                    }
                    record
                }
            };
            if let Some(Resolved {
                name,
                labels,
                ignored: ignore,
            }) = record.as_deref().and_then(labels::parse)
            {
                let cgroup = Arc::make_mut(of);
                cgroup.chart_id = chart_id(&name);
                cgroup.name = name;
                cgroup.labels = labels;
                ignored = ignore;
            }
        }
        *stage = Stage::Done;
        let cgroup = Arc::make_mut(of);
        let refused = if cgroup.chart_id.len() + "cgroup_".len() >= CHART_ID_MAX {
            tracing::info!("'{}' is disabled: its chart id is too long", cgroup.id);
            Some(Disabled::ChartId)
        } else if !cgroup.service && ignored {
            Some(Disabled::Label)
        } else if !cgroup.service && !self.config.enable_names.matches(&cgroup.name) {
            Some(Disabled::Name)
        } else if !cgroup.service && !self.config.enable_paths.matches(&cgroup.id) {
            Some(Disabled::Path)
        } else if taken.contains(&key(cgroup)) {
            tracing::error!(
                "chart id '{}' is in use; disabling '{}'",
                cgroup.chart_id,
                cgroup.id
            );
            Some(Disabled::Duplicate)
        } else {
            None
        };
        match refused {
            Some(why) => cgroup.state = State::Disabled(why),
            None => self.enable(cgroup, taken),
        }
    }

    fn refuse(of: &mut Arc<Cgroup>, stage: &mut Stage, why: Disabled) {
        *stage = Stage::Done;
        Arc::make_mut(of).state = State::Disabled(why);
    }

    fn helper_context(&self) -> helpers::Context<'_> {
        helpers::Context {
            stop: self.env.stop(),
            timeout: self.config.name_timeout,
            host_prefix: &self.env.setup.host_prefix,
        }
    }

    /// Gives it the labels of its charts and, to a container, its interfaces.
    fn enable(&self, cgroup: &mut Cgroup, taken: &mut Taken) {
        cgroup.state = State::Enabled;
        taken.insert(key(cgroup));
        if cgroup.service {
            labels::set(&mut cgroup.labels, "service_name", &cgroup.name, false);
            return;
        }
        if cgroup.orchestrator != Orchestrator::Kubernetes {
            labels::set(&mut cgroup.labels, "cgroup_name", &cgroup.name, false);
            if !cgroup.labels.iter().any(|label| label.name == "image") {
                labels::set(&mut cgroup.labels, "image", "", false);
            }
        }
        let Some(base) = self.config.hierarchy.main_base() else {
            return;
        };
        let directory = directory(base, &cgroup.id);
        let script = &self.config.network_script;
        for (host, guest) in helpers::network(&self.helper_context(), script, &directory) {
            tracing::info!("'{}' has the interface '{host}' as '{guest}'", cgroup.id);
            let interface = ContainerInterface::new(
                guest,
                cgroup.chart_type(),
                cgroup.context_prefix().into(),
                cgroup.labels.clone(),
            );
            let interfaces = &self.env.setup.shared.interfaces;
            interfaces.assign(&host, interface.clone());
            cgroup.interfaces.push((host, interface));
        }
    }

    /// Forgets what the walk did not find. A duplicate of an enabled one that is gone takes its place.
    fn remove_gone(&mut self) {
        let mut gone = Vec::new();
        self.nodes.retain(|_, node| {
            if !node.seen {
                gone.push(node.cgroup.clone());
            }
            node.seen
        });
        if gone.is_empty() {
            return;
        }
        let enabled = self.nodes.values().filter(|node| node.cgroup.is_enabled());
        let mut taken: Taken = enabled.map(|node| key(&node.cgroup)).collect();
        let mut free: HashSet<_> = gone
            .iter()
            .filter(|cgroup| cgroup.is_enabled())
            .map(|cgroup| key(cgroup))
            .filter(|key| !taken.contains(key))
            .collect();
        for at in 0..self.nodes.len() {
            if free.is_empty() {
                break;
            }
            let Some((_, node)) = self.nodes.get_index(at) else {
                break;
            };
            if node.cgroup.state != State::Disabled(Disabled::Duplicate)
                || !free.remove(&key(&node.cgroup))
            {
                continue;
            }
            let mut cgroup = node.cgroup.clone();
            self.enable(Arc::make_mut(&mut cgroup), &mut taken);
            if let Some((_, node)) = self.nodes.get_index_mut(at) {
                node.cgroup = cgroup;
            }
        }
        // after the duplicates: the successor of an owner takes its place before others may get it
        let interfaces = gone.iter().flat_map(|cgroup| &cgroup.interfaces);
        let claims = interfaces.map(|(host, interface)| (host.as_str(), interface));
        self.env.setup.shared.interfaces.release(claims);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{MemoryOptions, Setup, modules::cgroups::MODULE};

    #[test]
    fn names_from_paths() {
        assert_eq!(service_name("/system.slice/ssh.service"), "ssh");
        assert_eq!(service_name("/system.slice/a.b.service"), "a.b");
        assert_eq!(service_name("/x.service"), "/x");
        assert_eq!(chart_id("/system.slice/a.b"), "system-slice/a-b");
        assert_eq!(as_id("/system.slice/a b"), "system.slice/a_b");
        assert_eq!((chart_id("/"), chart_id("")), ("/".into(), "/".into()));
        assert!(is_kubernetes_container("/kubepods/pod1/abc"));
        assert!(!is_kubernetes_container("/kubepods/pod1"));
        assert!(!is_kubernetes_container("/pod1/abc"));
    }

    #[test]
    fn what_is_ready_does_not_wait_for_the_names_of_others() {
        let host = tempfile::tempdir().unwrap();
        // a parent is found before its child, and so is named first
        for id in ["system.slice/a.service", "quick.scope/slow.scope"] {
            let dir = host.path().join("sys/fs/cgroup").join(id);
            std::fs::create_dir_all(dir).unwrap();
        }
        let helper = host.path().join("helper");
        std::fs::create_dir_all(&helper).unwrap();
        // the helper of this one does not answer before it is killed
        let names = "/quick.scope\t*\t0\tquick_name\n/quick.scope/slow.scope\t*\thang\t\n";
        std::fs::write(helper.join("names"), names).unwrap();
        let fixtures = format!("{}/tests/fixtures/cgroups", env!("CARGO_MANIFEST_DIR"));
        let name = format!("{fixtures}/cgroup-name");
        let network = format!("{fixtures}/cgroup-network");
        let section = "plugin:cgroups";
        let options = MemoryOptions::new([
            (section, "use unified cgroups", "yes"),
            (section, "cgroup-name timeout", "3"),
            (section, "script to get cgroup names", name.as_str()),
            (
                section,
                "script to get cgroup network interfaces",
                network.as_str(),
            ),
        ]);
        let setup = Setup::with_lxc(options, host.path().into(), 1, false);
        let env = setup.env(&MODULE);
        let mut discovery = Discovery::new(&env, false);
        let registry = &setup.shared.cgroups;
        let enabled = |snapshot: &Snapshot| {
            let cgroups = snapshot.cgroups.iter().filter(|c| c.is_enabled());
            let mut names: Vec<String> = cgroups.map(|c| c.name.clone()).collect();
            names.sort();
            names
        };
        std::thread::scope(|scope| {
            let scanned = scope.spawn(move || discovery.scan());
            // one that is named is published while the helper of the next still runs; none appears under the name of
            // its path
            let start = Instant::now();
            loop {
                let names = enabled(&registry.snapshot());
                if names == ["a", "quick_name"] {
                    break;
                }
                assert!(names.is_empty() || names == ["a"], "{names:?}");
                assert!(start.elapsed() < Duration::from_secs(3));
                std::thread::sleep(Duration::from_millis(10));
            }
            assert!(!scanned.is_finished());
            assert!(!registry.wait_after(0, Duration::ZERO));
            let last = scanned.join().unwrap();
            assert_eq!(
                enabled(&last),
                ["/quick.scope/slow.scope", "a", "quick_name"]
            );
        });
    }
}
