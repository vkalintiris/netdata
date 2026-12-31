// SPDX-License-Identifier: GPL-3.0-or-later
#![cfg(target_os = "linux")]
//! Containers that share a network namespace: discovery and `/proc/net/dev` over the same host, in the orders in which
//! they can see the changes.

use std::{fs, path::Path, sync::Arc};

use nd_collect::{
    ModuleDef, Rig,
    modules::{
        self,
        linux::{
            ContainerInterface,
            cgroups::{Discovery, MODULE, Snapshot},
        },
    },
};
use tempfile::TempDir;

const SECTION: &str = "plugin:cgroups";

fn net_dev() -> &'static ModuleDef {
    modules::ALL
        .iter()
        .find(|m| m.name == "/proc/net/dev")
        .unwrap()
}

fn write(path: &Path, text: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}

/// The directory of one container. `run` tells apart two that have the same name.
fn id(name: &str, run: u32) -> String {
    format!("system.slice/docker-{name}{run:012}.scope")
}

/// A host whose interface `h1` every container has as `eth0`.
struct Host {
    dir: TempDir,
    rig: Rig,
    discovery: Discovery,
}

impl Host {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let at = |path: &str| dir.path().join(path);
        fs::create_dir_all(at("sys/fs/cgroup")).unwrap();
        let mut names = String::new();
        let mut links = String::new();
        for name in ["app", "sidecar", "third"] {
            for run in 1..=2 {
                let id = id(name, run);
                names += &format!("/{id}\t*\t0\t{name} image=\"{name}:{run}\"\n");
                links += &format!("{id}\th1\teth0\n");
            }
        }
        write(&at("helper/names"), &names);
        write(&at("helper/network"), &links);
        interfaces(dir.path(), &["h1"]);
        let helper = |name: &str| {
            format!(
                "{}/tests/fixtures/cgroups/{name}",
                env!("CARGO_MANIFEST_DIR")
            )
        };
        let (names, network) = (helper("cgroup-name"), helper("cgroup-network"));
        let options = [
            (SECTION, "use unified cgroups", "yes"),
            (SECTION, "script to get cgroup names", names.as_str()),
            (
                SECTION,
                "script to get cgroup network interfaces",
                network.as_str(),
            ),
        ];
        let rig = Rig::start(net_dev(), dir.path(), options).unwrap();
        let discovery = Discovery::new(&rig.setup.env(&MODULE), false);
        Self {
            dir,
            rig,
            discovery,
        }
    }

    fn directory(&self, name: &str, run: u32) -> std::path::PathBuf {
        self.dir.path().join("sys/fs/cgroup").join(id(name, run))
    }
    fn add(&self, name: &str, run: u32) {
        fs::create_dir_all(self.directory(name, run)).unwrap();
    }
    fn remove(&self, name: &str, run: u32) {
        fs::remove_dir(self.directory(name, run)).unwrap();
    }
    fn scan(&mut self) -> Arc<Snapshot> {
        self.discovery.scan()
    }
    /// One second of `/proc/net/dev`.
    fn tick(&mut self) {
        self.rig.after(1).unwrap();
    }
    fn add_and_see(&mut self, name: &str) {
        self.add(name, 1);
        self.scan();
        self.tick();
    }

    /// The containers whose charts of the interface are there now.
    fn charted(&self) -> Vec<&'static str> {
        let live = |name: &&str| {
            let chart = self.rig.recorder.chart(&format!("cgroup_{name}.net_eth0"));
            chart.is_some_and(|chart| !chart.obsolete)
        };
        ["app", "sidecar", "third"]
            .into_iter()
            .filter(live)
            .collect()
    }

    /// The containers for which the Function has network values.
    fn with_traffic(&mut self) -> Vec<String> {
        let snapshot = self.scan();
        let mut names: Vec<String> = snapshot
            .cgroups
            .iter()
            .filter(|c| c.interfaces.iter().any(|(_, i)| known(i)))
            .map(|c| c.name.clone())
            .collect();
        names.sort();
        names
    }

    fn image(&self, name: &str) -> String {
        let chart = self.rig.recorder.chart(&format!("cgroup_{name}.net_eth0"));
        chart.unwrap().label("image").unwrap().to_owned()
    }
}

fn known(interface: &Arc<ContainerInterface>) -> bool {
    !interface.traffic().0.is_nan()
}

fn interfaces(host: &Path, names: &[&str]) {
    let mut text = String::from("Inter-|\n face |\n");
    for name in names {
        text += &format!("{name}: 1000000 2000 3 4 5 6 7 8 500000 1000 11 12 13 14 15 16\n");
    }
    write(&host.join("proc/1/net/dev"), &text);
}

#[test]
fn the_owner_keeps_the_interface_while_it_lives() {
    let mut host = Host::new();
    host.add_and_see("app");
    for _ in 0..3 {
        // a sidecar that crashes again and again
        host.add_and_see("sidecar");
        assert_eq!(host.charted(), ["app"]);
        assert_eq!(host.with_traffic(), ["app"]);
        host.remove("sidecar", 1);
        // net_dev runs before discovery notices, and after
        host.tick();
        host.scan();
        host.tick();
        assert_eq!(host.charted(), ["app"]);
        assert_eq!(host.with_traffic(), ["app"]);
    }
    assert!(host.rig.recorder.chart("cgroup_sidecar.net_eth0").is_none());
}

#[test]
fn the_last_claim_wins_until_there_are_charts() {
    // found in one scan
    let mut host = Host::new();
    for name in ["app", "sidecar", "third"] {
        host.add(name, 1);
    }
    let found = host.scan();
    let last = found.cgroups.iter().rfind(|c| c.is_enabled()).unwrap();
    let last = last.name.clone();
    host.tick();
    assert_eq!(host.charted(), [last.as_str()]);
    assert_eq!(host.with_traffic(), [last.as_str()]);

    // found in two scans between which net_dev did not run
    let mut host = Host::new();
    host.add("app", 1);
    host.scan();
    host.add("sidecar", 1);
    host.scan();
    host.tick();
    assert_eq!(host.charted(), ["sidecar"]);
}

#[test]
fn the_first_of_the_others_takes_over() {
    let mut host = Host::new();
    host.add_and_see("app");
    host.add_and_see("sidecar");
    host.add_and_see("third");

    host.remove("app", 1);
    host.tick();
    assert_eq!(host.charted(), ["app"]);
    host.scan();
    host.tick();
    assert_eq!(host.charted(), ["sidecar"]);
    assert_eq!(host.image("sidecar"), "sidecar:1");
    assert_eq!(host.with_traffic(), ["sidecar"]);
    assert!(
        host.rig
            .recorder
            .chart("cgroup_app.net_eth0")
            .unwrap()
            .obsolete
    );

    // the old owner comes back: it waits for its turn
    host.add_and_see("app");
    assert_eq!(host.charted(), ["sidecar"]);
    host.remove("sidecar", 1);
    host.scan();
    // and a claim between the release and the next run of net_dev takes nothing
    host.add("sidecar", 2);
    host.scan();
    host.tick();
    assert_eq!(host.charted(), ["third"]);
    assert_eq!(host.with_traffic(), ["third"]);
}

#[test]
fn those_that_go_together_own_nothing_in_between() {
    let mut host = Host::new();
    host.add_and_see("app");
    host.add("sidecar", 1);
    host.scan();
    host.add("third", 1);
    host.scan();
    host.remove("app", 1);
    host.remove("sidecar", 1);
    host.scan();
    host.tick();
    assert_eq!(host.charted(), ["third"]);
    assert!(host.rig.recorder.chart("cgroup_sidecar.net_eth0").is_none());
}

#[test]
fn without_others_the_charts_stay_until_the_interface_goes() {
    let mut host = Host::new();
    host.add_and_see("app");
    host.add_and_see("sidecar");
    host.remove("sidecar", 1);
    host.scan();
    host.remove("app", 1);
    host.scan();
    host.tick();
    assert_eq!(host.charted(), ["app"]);
    assert!(
        host.rig
            .setup
            .shared
            .interfaces
            .container_of("h1")
            .is_none()
    );
    // the next one that comes has them, whoever it is
    host.add_and_see("third");
    assert_eq!(host.charted(), ["third"]);
    interfaces(host.dir.path(), &[]);
    host.tick();
    assert_eq!(host.charted(), [""; 0]);
    assert_eq!(host.with_traffic(), [""; 0]);
}

/// The new one of a name replaces the old one, whether discovery sees both at once, as a duplicate, or not.
#[test]
fn a_successor_of_the_same_name_keeps_the_place() {
    for (both_seen, shared) in [(false, false), (false, true), (true, false), (true, true)] {
        let mut host = Host::new();
        host.add_and_see("app");
        if shared {
            host.add_and_see("sidecar");
        }
        let before = host.scan();
        host.add("app", 2);
        if both_seen {
            host.scan();
            host.tick();
        }
        host.remove("app", 1);
        host.scan();
        host.tick();
        let case = (both_seen, shared);
        assert_eq!(host.charted(), ["app"], "{case:?}");
        assert_eq!(host.image("app"), "app:2", "{case:?}");
        assert_eq!(host.with_traffic(), ["app"], "{case:?}");
        let chart = host.rig.recorder.chart("cgroup_app.net_eth0").unwrap();
        assert!(chart.updates > 1, "{case:?}");
        // the old record says nothing more
        let old = before.cgroups.iter().find(|c| c.name == "app").unwrap();
        assert!(!known(&old.interfaces[0].1), "{case:?}");
    }
}

#[test]
fn a_successor_that_comes_later_waits() {
    let mut host = Host::new();
    host.add_and_see("app");
    host.add_and_see("sidecar");
    host.remove("app", 1);
    host.scan();
    host.tick();
    host.add("app", 2);
    host.scan();
    host.tick();
    assert_eq!(host.charted(), ["sidecar"]);
}
