// SPDX-License-Identifier: GPL-3.0-or-later
//! A client over a real socket in a temporary directory.

use app_groups::AppGroups;
use netipc::service::apps_lookup::{AppsLookupClient, ClientConfig};

use super::*;
use crate::{scan::Scanner, system::fake::Fake};

#[test]
fn clients_get_what_the_last_scan_found() {
    let mut system = Fake::default();
    system.start(1, 0, "init").cgroup = "/init.scope".into();
    let long = system.start(10, 1, "a-very-long-name-of-a-server");
    long.cgroup = "/docker/1".into();
    long.status.user = 1000;
    long.started = 77;
    system.start(11, 1, "lost");
    let mut scanner = Scanner::new(None);
    scanner.scan(&mut system, &AppGroups::parse("")).unwrap();

    let directory = tempfile::tempdir().unwrap();
    let endpoint = Endpoint {
        directory: Directory::open(directory.path()).unwrap(),
        token: 5,
    };
    let server = Server::start(&endpoint, move |ids| {
        Answer::new(ids, scanner.number, &scanner.table, &scanner.cgroups)
    })
    .unwrap();

    let config = ClientConfig {
        supported_profiles: PROFILES,
        preferred_profiles: PREFERRED_PROFILE,
        auth_token: endpoint.token,
        ..ClientConfig::default()
    };
    let mut client = AppsLookupClient::new(&endpoint.directory.path, SERVICE, config);
    let start = Instant::now();
    while !client.ready() {
        assert!(start.elapsed() < Duration::from_secs(20));
        client.refresh();
        std::thread::sleep(Duration::from_millis(10));
    }
    let response = client.call(&[10, 1, 11, 99]).unwrap();
    assert_eq!((response.item_count, response.generation), (4, 1));
    let item = response.item(0).unwrap();
    assert_eq!(
        (item.status, item.pid, item.ppid, item.uid),
        (PID_LOOKUP_KNOWN, 10, 1, 1000)
    );
    assert_eq!(item.starttime, 77);
    assert_eq!(item.comm.as_bytes(), b"a-very-long-nam");
    assert_eq!(item.cgroup_status, APPS_CGROUP_UNKNOWN_RETRY_LATER);
    assert_eq!(item.cgroup_path.as_bytes(), b"/docker/1");
    let item = response.item(1).unwrap();
    assert_eq!(item.cgroup_status, APPS_CGROUP_HOST_ROOT);
    assert_eq!(item.cgroup_path.as_bytes(), b"");
    assert_eq!(
        response.item(2).unwrap().cgroup_status,
        APPS_CGROUP_UNKNOWN_RETRY_LATER
    );
    assert_eq!(response.item(3).unwrap().status, PID_LOOKUP_UNKNOWN);
    assert_eq!(server.requests.answered.load(Relaxed), 1);
}
