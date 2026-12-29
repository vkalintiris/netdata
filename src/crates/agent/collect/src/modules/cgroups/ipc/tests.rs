// SPDX-License-Identifier: GPL-3.0-or-later
//! Both services, asked by the clients of `netipc`, over a tree of directories that stands for that of the kernel.

use std::{
    fs,
    path::Path,
    time::{Duration, Instant},
};

use netipc::{
    protocol::{
        CGROUP_LOOKUP_KNOWN as KNOWN, CGROUP_LOOKUP_UNKNOWN_PERMANENT as PERMANENT,
        CGROUP_LOOKUP_UNKNOWN_RETRY_LATER as RETRY, CgroupsResponseView, PROFILE_BASELINE,
        PROFILE_SHM_FUTEX, PROFILE_SHM_HYBRID,
    },
    service::{cgroups_lookup, cgroups_snapshot},
};
use tempfile::TempDir;

use super::*;
use crate::{MemoryOptions, Recorder, Setup, modules::cgroups::MODULE};

const ID: &str = "0123456789abcdef0123456789abcdef";
const PROFILES: u32 = PROFILE_BASELINE | PROFILE_SHM_HYBRID | PROFILE_SHM_FUTEX;
const PATIENCE: Duration = Duration::from_secs(10);

fn host(cgroups: &[&str]) -> TempDir {
    let dir = tempfile::tempdir().unwrap();
    fs::create_dir_all(dir.path().join("sys/fs/cgroup")).unwrap();
    fs::create_dir_all(dir.path().join("run")).unwrap();
    for id in cgroups {
        add(dir.path(), id);
    }
    dir
}

fn add(host: &Path, id: &str) {
    let dir = host.join("sys/fs/cgroup").join(id.trim_start_matches('/'));
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("cgroup.procs"), "").unwrap();
}

/// The module with its servers, over the tree of `host`.
struct Served {
    host: TempDir,
    endpoint: Endpoint,
    setup: std::sync::Arc<Setup>,
    running: Option<crate::Running>,
}

impl Served {
    fn new(host: TempDir) -> Self {
        let section = "plugin:cgroups";
        let options = MemoryOptions::new([
            (section, "use unified cgroups", "yes"),
            (section, "check for new cgroups every", "3600"),
        ]);
        let setup = Setup::with_lxc(options, host.path().into(), 1, false);
        let run_dir = host.path().join("run");
        let endpoint = Endpoint::new(run_dir.to_str().unwrap().into(), ID).unwrap();
        let running = crate::start(&[MODULE], &setup, Recorder::new());
        assert!(setup.shared.cgroups.wait_after(0, PATIENCE));
        serve(&setup.env(&MODULE), &endpoint);
        Self {
            host,
            endpoint,
            setup,
            running: Some(running),
        }
    }

    fn scan(&self) {
        let registry = &self.setup.shared.cgroups;
        let generation = registry.snapshot().generation;
        registry.request_scan();
        assert!(registry.wait_after(generation, PATIENCE));
    }

    fn snapshot_client(&self, token: u64) -> cgroups_snapshot::CgroupsClient {
        let config = cgroups_snapshot::ClientConfig {
            supported_profiles: PROFILES,
            preferred_profiles: PROFILE_SHM_FUTEX,
            auth_token: token,
            ..Default::default()
        };
        cgroups_snapshot::CgroupsClient::new(&self.endpoint.run_dir, "cgroups-snapshot", config)
    }

    fn lookup_client(&self) -> cgroups_lookup::CgroupsLookupClient {
        let config = cgroups_lookup::ClientConfig {
            supported_profiles: PROFILES,
            preferred_profiles: PROFILE_SHM_FUTEX,
            auth_token: self.endpoint.token,
            ..Default::default()
        };
        cgroups_lookup::CgroupsLookupClient::new(&self.endpoint.run_dir, "cgroups-lookup", config)
    }
}

impl Drop for Served {
    fn drop(&mut self) {
        if let Some(running) = self.running.take() {
            assert_eq!(running.stop(PATIENCE), Vec::<String>::new());
        }
    }
}

fn connect(mut refresh: impl FnMut() -> bool) {
    let start = Instant::now();
    while !refresh() {
        assert!(start.elapsed() < PATIENCE, "no server");
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// `(name, path under the tree, options, enabled)` of each.
fn all(client: &mut cgroups_snapshot::CgroupsClient) -> Vec<(String, String, u32, u32)> {
    let view = client.call_snapshot().unwrap();
    assert_eq!(view.systemd_enabled, 1);
    (0..view.item_count)
        .map(|at| {
            let item = view.item(at).unwrap();
            let name = item.name.as_str().unwrap().to_owned();
            assert_eq!(item.hash, fnv(name.as_bytes()));
            let path = item.path.as_str().unwrap();
            let path = path
                .rsplit_once("sys/fs/cgroup")
                .map_or("", |(_, under)| under);
            (name, path.to_owned(), item.options, item.enabled)
        })
        .collect()
}

fn fnv(bytes: &[u8]) -> u32 {
    bytes.iter().fold(2_166_136_261, |hash, byte| {
        (hash ^ u32::from(*byte)).wrapping_mul(16_777_619)
    })
}

#[test]
fn the_snapshot() {
    let served = Served::new(host(&["/system.slice/a.service", "/x.scope", "/y.slice"]));
    fs::remove_file(
        served
            .host
            .path()
            .join("sys/fs/cgroup/x.scope/cgroup.procs"),
    )
    .unwrap();
    let mut client = served.snapshot_client(served.endpoint.token);
    connect(|| {
        client.refresh();
        client.ready()
    });
    let mut found = all(&mut client);
    found.sort();
    let item = |name: &str, path: &str, options, enabled| {
        (name.to_owned(), path.to_owned(), options, enabled)
    };
    // only a cgroup with the file has a path, and only one that is enabled too says so
    assert_eq!(
        found,
        [
            item("cgroup_/", "", 4, 0),
            item("cgroup_system-slice", "", 4, 0),
            item("cgroup_x-scope", "", 4, 0),
            item("cgroup_y-slice", "/y.slice/cgroup.procs", 4, 0),
            item("systemd_a", "/system.slice/a.service/cgroup.procs", 6, 1),
        ]
    );
}

fn ask(
    client: &mut cgroups_lookup::CgroupsLookupClient,
    paths: &[&str],
) -> Vec<(u16, u16, String)> {
    let request: Vec<&[u8]> = paths.iter().map(|path| path.as_bytes()).collect();
    let view = client.call(&request).unwrap();
    assert_eq!(view.item_count as usize, paths.len());
    (0..view.item_count)
        .map(|at| {
            let item = view.item(at).unwrap();
            assert_eq!(item.path.as_bytes(), request[at as usize]);
            let name = item.name.as_str().unwrap().to_owned();
            (item.status, item.orchestrator, name)
        })
        .collect()
}

#[test]
fn the_lookup() {
    let served = Served::new(host(&["/system.slice/a.service", "/x.scope"]));
    let mut client = served.lookup_client();
    connect(|| {
        client.refresh();
        client.ready()
    });
    let answers = ask(
        &mut client,
        &[
            "/system.slice/a.service",
            "/../a.service",
            "/../../system.slice/a.service",
            "/../nothing",
            "/../a.service/..",
            "relative",
            "/user/a",
        ],
    );
    let known = (KNOWN, 1, "a".to_owned());
    let status = |status| (status, 0, String::new());
    assert_eq!(
        answers,
        [
            known.clone(),
            known.clone(),
            known,
            status(RETRY),
            status(RETRY),
            status(PERMANENT),
            status(PERMANENT),
        ]
    );
    assert_eq!(served.setup.shared.cgroups.scans(), (1, 0));

    // a miss that a scan can find wakes discovery
    add(served.host.path(), "/system.slice/b.service");
    let generation = served.setup.shared.cgroups.snapshot().generation;
    assert_eq!(
        ask(&mut client, &["/system.slice/b.service"]),
        [status(RETRY)]
    );
    assert!(served.setup.shared.cgroups.wait_after(generation, PATIENCE));
    assert_eq!(
        ask(&mut client, &["/system.slice/b.service"]),
        [(KNOWN, 1, "b".to_owned())]
    );
    assert_eq!(served.setup.shared.cgroups.scans(), (1, 1));
    let counts = served.setup.shared.cgroups.lookups.counts();
    assert_eq!((counts.signalled, counts.failed), (1, 0));
    assert!(counts.responded > 0);
    assert_eq!(counts.durations.iter().sum::<u64>(), counts.responded);

    fs::remove_dir_all(
        served
            .host
            .path()
            .join("sys/fs/cgroup/system.slice/b.service"),
    )
    .unwrap();
    served.scan();
    assert_eq!(
        ask(&mut client, &["/system.slice/b.service"]),
        [status(RETRY)]
    );
}

#[test]
fn a_busy_host_fits() {
    let ids: Vec<String> = (0..600)
        .map(|at| format!("/system.slice/{}{at}.service", "x".repeat(100)))
        .collect();
    let ids: Vec<&str> = ids.iter().map(String::as_str).collect();
    let served = Served::new(host(&ids));

    let mut client = served.snapshot_client(served.endpoint.token);
    connect(|| {
        client.refresh();
        client.ready()
    });
    // far more than the 64 KiB of C hold
    assert_eq!(
        all(&mut client).len(),
        served.setup.shared.cgroups.snapshot().cgroups.len()
    );

    // the lookup pages: all paths are answered, in several requests of the client
    let config = cgroups_lookup::ClientConfig {
        supported_profiles: PROFILES,
        auth_token: served.endpoint.token,
        max_logical_lookup_items: 1000,
        max_logical_lookup_subcalls: 100,
        max_logical_lookup_response_bytes: 1 << 20,
        ..Default::default()
    };
    let mut lookup = cgroups_lookup::CgroupsLookupClient::new(
        &served.endpoint.run_dir,
        "cgroups-lookup",
        config,
    );
    connect(|| {
        lookup.refresh();
        lookup.ready()
    });
    let answers = ask(&mut lookup, &ids);
    assert!(answers.iter().all(|answer| answer.0 == KNOWN));
}

#[test]
fn a_response_that_is_too_small_takes_what_fits() {
    let ids: Vec<String> = (0..20).map(|at| format!("/c{at}")).collect();
    let ids: Vec<&str> = ids.iter().map(String::as_str).collect();
    let served = Served::new(host(&ids));
    let handler = snapshot::handler(served.setup.clone(), Arc::new(Stores::default()));
    let mut request = [0; 4];
    request[..2].copy_from_slice(&1u16.to_ne_bytes());
    let mut response = vec![0; 1024];
    let length = handler(&request, &mut response).unwrap();
    let view = CgroupsResponseView::decode(&response[..length]).unwrap();
    assert!(
        (1..20).contains(&view.item_count),
        "{} items",
        view.item_count
    );
    // whole ones, the first of the list
    for at in 0..view.item_count {
        let item = view.item(at).unwrap();
        assert!(item.name.as_str().unwrap().starts_with("cgroup_"));
    }
}

#[test]
fn who_is_served() {
    let served = Served::new(host(&["/system.slice/a.service"]));
    let mut good = served.snapshot_client(served.endpoint.token);
    connect(|| {
        good.refresh();
        good.ready()
    });
    let mut wrong = served.snapshot_client(served.endpoint.token ^ 1);
    wrong.refresh();
    assert!(!wrong.ready());

    // two at once, and no more
    let mut second = served.snapshot_client(served.endpoint.token);
    connect(|| {
        second.refresh();
        second.ready()
    });
    let mut third = served.snapshot_client(served.endpoint.token);
    third.refresh();
    assert!(!third.ready());
    drop(second);
    connect(|| {
        third.refresh();
        third.ready()
    });
    assert_eq!(all(&mut good).len(), 3);
}

#[test]
fn an_old_socket_file_is_replaced() {
    let host = host(&["/system.slice/a.service"]);
    let socket = host.path().join("run/cgroups-snapshot.sock");
    drop(std::os::unix::net::UnixListener::bind(&socket).unwrap());
    assert!(socket.exists());
    let served = Served::new(host);
    let mut client = served.snapshot_client(served.endpoint.token);
    connect(|| {
        client.refresh();
        client.ready()
    });
    assert_eq!(all(&mut client).len(), 3);
}

#[test]
fn the_endpoint() {
    assert!(Endpoint::new("/run/netdata".into(), ID).is_some());
    assert_eq!(Endpoint::new(String::new(), ID), None);
    assert_eq!(Endpoint::new("/run/netdata".into(), "x"), None);
}
