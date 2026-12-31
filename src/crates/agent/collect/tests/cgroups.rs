// SPDX-License-Identifier: GPL-3.0-or-later
#![cfg(target_os = "linux")]
//! Discovery over trees of directories that stand for those of the kernel, with helpers that answer from a table.
//!
//! The fixtures `tests/fixtures/cgroups/*.json` hold what the C daemon did with the same trees, tables and options: it ran
//! in a user and mount namespace with the tree mounted over `/sys/fs/cgroup`. `expected` are the types and labels of its
//! charts, and `calls` how it ran the two helpers.

use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};

use nd_collect::{
    MemoryOptions, Recorder, Setup,
    modules::linux::cgroups::{
        Cgroup, Disabled, Discovery, Hierarchy, MODULE, Orchestrator, Snapshot, State,
    },
};
use serde_json::Value;
use tempfile::TempDir;

const SECTION: &str = "plugin:cgroups";

fn helper(name: &str) -> String {
    format!(
        "{}/tests/fixtures/cgroups/{name}",
        env!("CARGO_MANIFEST_DIR")
    )
}

fn write(path: &Path, text: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}

/// A host under a temporary directory.
struct Host {
    dir: TempDir,
    unified: bool,
}

impl Host {
    fn new(unified: bool, cgroups: &[&str]) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let host = Self { dir, unified };
        for base in host.bases() {
            fs::create_dir_all(base).unwrap();
        }
        host.answers("names", &[]);
        cgroups.iter().for_each(|id| host.add(id));
        host
    }
    fn path(&self) -> &Path {
        self.dir.path()
    }
    fn bases(&self) -> Vec<PathBuf> {
        let root = self.path().join("sys/fs/cgroup");
        if self.unified {
            vec![root]
        } else {
            ["cpuacct", "blkio", "memory"]
                .map(|name| root.join(name))
                .to_vec()
        }
    }
    fn add(&self, id: &str) {
        for base in self.bases() {
            fs::create_dir_all(base.join(id.trim_start_matches('/'))).unwrap();
        }
    }
    fn remove(&self, id: &str) {
        for base in self.bases() {
            fs::remove_dir_all(base.join(id.trim_start_matches('/'))).unwrap();
        }
    }
    /// The table of one helper, one line of tab separated fields each.
    fn answers(&self, helper: &str, lines: &[Vec<String>]) {
        let text: String = lines.iter().map(|line| line.join("\t") + "\n").collect();
        write(&self.path().join("helper").join(helper), &text);
    }
    /// How the helpers were run, without the directory of the host.
    fn calls(&self) -> Vec<String> {
        let text = fs::read_to_string(self.path().join("helper/calls")).unwrap_or_default();
        let prefix = self.path().to_str().unwrap();
        text.lines().map(|line| line.replace(prefix, "")).collect()
    }
    fn setup(&self, options: &[(&str, &str)]) -> (Arc<Setup>, Arc<MemoryOptions>) {
        let names = helper("cgroup-name");
        let network = helper("cgroup-network");
        let given = [
            (
                "use unified cgroups",
                if self.unified { "yes" } else { "no" },
            ),
            ("script to get cgroup names", names.as_str()),
            ("script to get cgroup network interfaces", network.as_str()),
        ];
        let all = given.iter().chain(options);
        let options = MemoryOptions::new(all.map(|(name, value)| (SECTION, *name, *value)));
        let setup = Setup::bare(options.clone(), self.path().into(), 1);
        (setup, options)
    }
    fn discovery(&self, options: &[(&str, &str)]) -> (Discovery, Arc<Setup>) {
        let (setup, _) = self.setup(options);
        (Discovery::new(&setup.env(&MODULE), false), setup)
    }
}

fn find<'a>(snapshot: &'a Snapshot, id: &str) -> Option<&'a Cgroup> {
    snapshot.cgroups.iter().find(|c| c.id == id).map(|c| &**c)
}

fn of<'a>(snapshot: &'a Snapshot, id: &str) -> &'a Cgroup {
    find(snapshot, id).unwrap_or_else(|| panic!("no {id}"))
}

fn label<'a>(cgroup: &'a Cgroup, name: &str) -> Option<&'a str> {
    let label = cgroup.labels.iter().find(|label| label.name == name)?;
    Some(&label.value)
}

fn line(fields: &[&str]) -> Vec<String> {
    fields.iter().map(|field| (*field).to_owned()).collect()
}

fn text(value: &Value) -> &str {
    value.as_str().unwrap()
}

fn rows(value: &Value) -> Vec<Vec<String>> {
    let row = |row: &Value| {
        let fields = row.as_array().unwrap().iter();
        fields.map(|f| text(f).to_owned()).collect()
    };
    value.as_array().unwrap().iter().map(row).collect()
}

type Charts = BTreeMap<String, (String, BTreeMap<String, String>)>;

fn like_c(name: &str) {
    let path = helper(&format!("{name}.json"));
    let fixture: Value = serde_json::from_str(&fs::read_to_string(path).unwrap()).unwrap();
    let unified = fixture["version"] == 2;
    let kubernetes = fixture["kubernetes"] == true;
    let cgroups: Vec<_> = fixture["cgroups"]
        .as_array()
        .unwrap()
        .iter()
        .map(text)
        .collect();
    let host = Host::new(unified, &cgroups);
    if fixture["proxmox"] == true {
        fs::create_dir_all(host.path().join("etc/pve")).unwrap();
    }
    for (pid, (id, comm)) in (100..).zip(fixture["procs"].as_object().unwrap()) {
        let base = &host.bases()[0];
        let procs = base.join(id.trim_start_matches('/')).join("cgroup.procs");
        write(&procs, &format!("{pid}\n"));
        let comm = format!("{}\n", text(comm));
        write(&host.path().join(format!("proc/{pid}/comm")), &comm);
    }
    host.answers("names", &rows(&fixture["names"]));
    host.answers("network", &rows(&fixture["network"]));

    let timeout = fixture["timeout"].to_string();
    let mut options = vec![("cgroup-name timeout", timeout.as_str())];
    if let Some(pattern) = fixture["names_pattern"].as_str() {
        options.push(("enable by default cgroups names matching", pattern));
    }
    let (setup, _) = host.setup(&options);
    let mut discovery = Discovery::new(&setup.env(&MODULE), kubernetes);
    let mut snapshot = discovery.scan();
    for _ in 0..11 {
        snapshot = discovery.scan();
    }

    let ours: Charts = snapshot
        .cgroups
        .iter()
        .filter(|c| c.is_enabled())
        .map(|c| {
            let labels = c.labels.iter().map(|l| (l.name.clone(), l.value.clone()));
            (
                c.chart_type(),
                (c.context_prefix().into(), labels.collect()),
            )
        })
        .collect();
    let expected: Charts = fixture["expected"]
        .as_object()
        .unwrap()
        .iter()
        .map(|(chart, of)| {
            let labels = of["labels"].as_object().unwrap().iter();
            let labels = labels.map(|(name, value)| (name.clone(), text(value).to_owned()));
            (
                chart.clone(),
                (text(&of["context"]).into(), labels.collect()),
            )
        })
        .collect();
    assert_eq!(ours, expected, "{name}");

    let mut calls = host.calls();
    calls.sort();
    let mut expected: Vec<_> = fixture["calls"]
        .as_array()
        .unwrap()
        .iter()
        .map(text)
        .collect();
    expected.sort_unstable();
    assert_eq!(calls, expected, "{name}");
}

#[test]
fn names_retries_and_labels_like_c() {
    like_c("life");
}

#[test]
fn containers_of_docker_and_podman_like_c() {
    like_c("docker");
    // but for the monitor of Podman, which C draws
    like_c("podman");
}

#[test]
fn containers_of_lxc_and_nspawn_like_c() {
    like_c("lxc");
    like_c("nspawn");
}

#[test]
fn virtual_machines_and_proxmox_like_c() {
    like_c("libvirt");
    like_c("proxmox");
}

#[test]
fn version_1_and_kubernetes_like_c() {
    like_c("legacy");
    like_c("k8s");
}

#[test]
fn the_life_of_cgroups_in_version_2() {
    life(true);
}

#[test]
fn the_life_of_cgroups_in_version_1() {
    life(false);
}

/// Found, waiting, enabled or not, gone, and back.
fn life(unified: bool) {
    let web = "/system.slice/docker-0123456789abcdef.scope";
    let first = "/system.slice/a.slice/dup.service";
    let second = "/system.slice/b.slice/dup.service";
    let host = Host::new(
        unified,
        &[
            "/system.slice/ssh.service",
            web,
            first,
            second,
            "/init.scope",
        ],
    );
    host.answers(
        "names",
        &[
            line(&[web, "1", "2", ""]),
            line(&[web, "2", "0", "web image=\"a\""]),
            line(&[web, "3", "0", "web2 image=\"b\""]),
        ],
    );
    host.answers(
        "network",
        &[line(&["0123456789abcdef.scope", "veth0", "eth0"])],
    );
    let (mut discovery, setup) = host.discovery(&[]);
    let registry = &setup.shared.cgroups;
    let interfaces = &setup.shared.interfaces;
    assert_eq!(registry.snapshot().generation, 0);

    // the helper wants to be asked again
    let waiting = discovery.scan();
    assert_eq!(waiting.generation, 1);
    assert_eq!(of(&waiting, web).state, State::Pending);
    assert!(!of(&waiting, web).is_known());
    assert_eq!(of(&waiting, "/").state, State::Disabled(Disabled::Path));
    // a scope, so its name is asked for although it will not be monitored
    assert_eq!(of(&waiting, "/init.scope").state, State::Pending);
    let ssh = of(&waiting, "/system.slice/ssh.service");
    assert_eq!(
        (ssh.name.as_str(), ssh.chart_type().as_str()),
        ("ssh", "systemd_ssh")
    );
    assert_eq!(ssh.orchestrator, Orchestrator::Systemd);
    assert_eq!(label(ssh, "service_name"), Some("ssh"));
    assert!(ssh.is_enabled() && ssh.service);
    // of two services with one name, the one that was found first
    let mut dups = [first, second];
    if !of(&waiting, first).is_enabled() {
        dups.swap(0, 1);
    }
    let [winner, other] = dups;
    assert!(of(&waiting, winner).is_enabled());
    assert_eq!(
        of(&waiting, other).state,
        State::Disabled(Disabled::Duplicate)
    );
    assert_eq!(
        of(&waiting, other).options(unified),
        1 | 2 | u32::from(unified) << 2
    );

    let named = discovery.scan();
    let container = of(&named, web);
    assert_eq!(container.state, State::Enabled);
    assert_eq!(container.chart_type(), "cgroup_web");
    assert_eq!(container.ipc_name(), "cgroup_web");
    assert_eq!(container.orchestrator, Orchestrator::Docker);
    assert_eq!(label(container, "cgroup_name"), Some("web"));
    assert_eq!(label(container, "image"), Some("a"));
    let link = interfaces.container_of("veth0").unwrap();
    assert_eq!(
        (link.device.as_str(), link.type_id.as_str()),
        ("eth0", "cgroup_web")
    );
    assert!(Arc::ptr_eq(&link, &container.interfaces[0].1));
    // what a reader holds does not change
    assert_eq!(of(&waiting, web).state, State::Pending);
    // and it is asked no more
    let calls = host.calls().len();
    let same = discovery.scan();
    assert_eq!(host.calls().len(), calls);
    assert!(Arc::ptr_eq(&same.cgroups[0], &named.cgroups[0]));
    assert!(Arc::ptr_eq(&registry.snapshot(), &same));

    // gone: the duplicate takes the place of the other
    host.remove(web);
    host.remove(winner);
    let gone = discovery.scan();
    assert!(find(&gone, web).is_none() && find(&gone, winner).is_none());
    assert!(interfaces.container_of("veth0").is_none());
    let promoted = of(&gone, other);
    assert_eq!(promoted.state, State::Enabled);
    assert_eq!(label(promoted, "service_name"), Some("dup"));
    assert_eq!(promoted.instance, of(&same, other).instance);

    // back, under another name, as a new one
    host.add(web);
    host.add(winner);
    let back = discovery.scan();
    let container = of(&back, web);
    assert_eq!(
        (container.name.as_str(), label(container, "image")),
        ("web2", Some("b"))
    );
    assert!(container.instance > of(&named, web).instance);
    assert_eq!(
        interfaces.container_of("veth0").unwrap().type_id,
        "cgroup_web2"
    );
    assert_eq!(
        of(&back, winner).state,
        State::Disabled(Disabled::Duplicate)
    );
    // gone and back between two scans is the same one
    host.remove(web);
    host.add(web);
    let again = discovery.scan();
    assert_eq!(of(&again, web).instance, container.instance);

    // a duplicate that goes changes nothing for the others
    host.remove(winner);
    let less = discovery.scan();
    assert!(of(&less, other).is_enabled());
}

#[test]
fn thousands_come_and_go() {
    for unified in [true, false] {
        let service = |n: usize| format!("/system.slice/s{n}.service");
        let host = Host::new(unified, &[]);
        (0..3000).for_each(|n| host.add(&service(n)));
        let (mut discovery, _setup) = host.discovery(&[("max cgroups to allow", "5000")]);
        let services = |s: &Snapshot| s.cgroups.iter().filter(|c| c.service).count();
        let instances =
            |s: &Snapshot| -> BTreeSet<u64> { s.cgroups.iter().map(|c| c.instance).collect() };

        let first = discovery.scan();
        assert_eq!(services(&first), 3000);
        assert!(first.cgroups.iter().all(|c| c.is_known()));

        (0..1500).for_each(|n| host.remove(&service(n * 2)));
        (3000..4000).for_each(|n| host.add(&service(n)));
        let second = discovery.scan();
        assert_eq!(services(&second), 2500);
        let new = instances(&second).difference(&instances(&first)).count();
        assert_eq!(new, 1000);

        (0..1500).for_each(|n| host.add(&service(n * 2)));
        let third = discovery.scan();
        assert_eq!(services(&third), 4000);
        assert_eq!(instances(&third).len(), third.cgroups.len());
        assert!(
            third
                .cgroups
                .iter()
                .filter(|c| c.service)
                .all(|c| c.is_enabled())
        );
        assert!(host.calls().is_empty());
    }
}

#[test]
fn the_limits_of_number_and_depth() {
    let host = Host::new(true, &["/a/b/c", "/system.slice/x.service"]);
    let (mut discovery, setup) = host.discovery(&[("max cgroups depth to monitor", "2")]);
    let snapshot = discovery.scan();
    let ids: BTreeSet<_> = snapshot.cgroups.iter().map(|c| c.id.as_str()).collect();
    let expected = [
        "/",
        "/a",
        "/a/b",
        "/system.slice",
        "/system.slice/x.service",
    ];
    assert_eq!(ids, expected.into());
    let registry = &setup.shared.cgroups;
    assert!(registry.can_be_found("/system.slice/new.service"));
    assert!(!registry.can_be_found("/a/b/c"));
    assert!(!registry.can_be_found("/init.scope/x"));
    assert!(!registry.can_be_found("relative"));

    let host = Host::new(true, &["/a", "/b"]);
    let (mut discovery, _setup) = host.discovery(&[("max cgroups to allow", "3")]);
    assert_eq!(discovery.scan().cgroups.len(), 3);
    host.add("/c");
    assert_eq!(discovery.scan().cgroups.len(), 3);
    // the one that is gone still counts in the scan that misses it
    host.remove("/a");
    assert_eq!(discovery.scan().cgroups.len(), 2);
    assert_eq!(discovery.scan().cgroups.len(), 3);
}

#[test]
fn a_controller_of_version_1_that_is_missing() {
    let host = Host::new(false, &["/x"]);
    fs::remove_dir_all(host.path().join("sys/fs/cgroup/blkio")).unwrap();
    let (mut discovery, _setup) = host.discovery(&[]);
    let snapshot = discovery.scan();
    let Hierarchy::Legacy {
        cpuacct,
        blkio,
        memory,
        ..
    } = &snapshot.hierarchy
    else {
        panic!("{:?}", snapshot.hierarchy);
    };
    assert!(cpuacct.is_some() && blkio.is_none() && memory.is_some());
    assert_eq!(snapshot.cgroups.len(), 2);
    let files: Vec<_> = snapshot.hierarchy.procs_files("/x").collect();
    assert!(files[0].ends_with("sys/fs/cgroup/cpuset/x/cgroup.procs"));
}

#[test]
fn options_and_mounts() {
    let host = Host::new(true, &[]);
    let mountinfo = "30 23 0:26 / /sys/fs/cg rw - cgroup2 cgroup2 rw,nsdelegate\n";
    write(&host.path().join("proc/self/mountinfo"), mountinfo);
    fs::create_dir_all(host.path().join("sys/fs/cg")).unwrap();
    let (setup, options) = host.setup(&[("check for new cgroups every", "0")]);
    let discovery = Discovery::new(&setup.env(&MODULE), false);
    assert_eq!(discovery.scan_every(), Duration::from_secs(1));
    let mut discovery = discovery;
    let expected = Hierarchy::Unified(Some(host.path().join("sys/fs/cg")));
    assert_eq!(discovery.scan().hierarchy, expected);
    // every option of C, registered in its order
    let names: Vec<_> = options
        .section(SECTION)
        .into_iter()
        .map(|(n, _)| n)
        .collect();
    let mut expected = vec![
        "cgroup-name timeout",
        "update every",
        "check for new cgroups every",
        "use unified cgroups",
        "max cgroups to allow",
        "max cgroups depth to monitor",
        "enable by default cgroups matching",
        "enable by default cgroups names matching",
        "search for cgroups in subpaths matching",
        "script to get cgroup names",
        "script to get cgroup network interfaces",
        "run script to rename cgroups matching",
        "cgroups to match as systemd services",
    ];
    let mut registered = names;
    registered.sort();
    expected.sort_unstable();
    assert_eq!(registered, expected);
}

#[test]
fn the_thread_and_its_schedule() {
    let host = Host::new(true, &["/system.slice/a.service"]);
    let (setup, _) = host.setup(&[("check for new cgroups every", "3600")]);
    let recorder = Recorder::new();
    let running = nd_collect::start(&[MODULE], &setup, recorder.clone());
    let registry = &setup.shared.cgroups;
    let patience = Duration::from_secs(10);

    // at once, and not after the first interval
    assert!(registry.wait_after(0, patience));
    assert_eq!(registry.snapshot().cgroups.len(), 3);

    host.add("/system.slice/b.service");
    let generation = registry.snapshot().generation;
    assert!(registry.request_scan());
    assert!(registry.wait_after(generation, patience));
    assert!(find(&registry.snapshot(), "/system.slice/b.service").is_some());
    let generation = registry.snapshot().generation;
    registry.read_failed();
    assert!(registry.wait_after(generation, patience));
    assert_eq!(registry.scans(), (2, 1));

    let start = Instant::now();
    let chart = loop {
        let chart = recorder.chart("netdata.collector_cgroups_discovery_scans");
        match chart {
            Some(chart) if chart.value("discovery_scans_opportunistic") == Some(1) => break chart,
            _ => assert!(start.elapsed() < patience, "no chart"),
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    assert_eq!(chart.context, "netdata.collector.cgroups.discovery.scans");
    assert_eq!(
        (chart.plugin.as_str(), chart.priority),
        ("cgroups.plugin", 43002)
    );
    assert_eq!(running.stop(patience), Vec::<String>::new());
}

#[test]
fn a_helper_that_hangs_does_not_hold_the_stop() {
    let host = Host::new(true, &["/x.scope"]);
    host.answers("names", &[line(&["/x.scope", "*", "hang", ""])]);
    let (setup, _) = host.setup(&[]);
    let running = nd_collect::start(&[MODULE], &setup, Recorder::new());
    let start = Instant::now();
    while host.calls().is_empty() {
        assert!(start.elapsed() < Duration::from_secs(10), "no helper");
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(running.stop(Duration::from_secs(10)), Vec::<String>::new());
    assert!(start.elapsed() < Duration::from_secs(10));
}
