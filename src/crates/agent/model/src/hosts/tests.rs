// SPDX-License-Identifier: GPL-3.0-or-later
use std::sync::Arc;

use nd_storage::TierStatistics;

use crate::{testing::*, *};

#[test]
fn a_child_that_left_is_archived_and_comes_back() {
    let hooks = Arc::new(Daemon::default());
    let (hosts, _, engine) = daemon(hooks.clone());
    *hooks.data.lock() = known_data();
    let spec = host_spec(CHILD, "child", std::slice::from_ref(&engine));
    let pin = hosts.define_host(&spec, 1000).unwrap();
    let id = pin.attach(1000).unwrap();
    let chart = pin.define_chart(&a_chart(), 1000).unwrap();
    pin.set_variable("$x", 5.0);
    pin.detach(id, 1000);
    hooks.take();

    let host = Arc::clone(&pin);
    hosts.clean_up(1100);
    assert!(!chart.flags().contains(ChartFlags::OBSOLETE));
    hosts.clean_up(1101);
    assert!(chart.flags().contains(ChartFlags::OBSOLETE));
    hooks.data.lock().receiving.now = 1;
    assert_eq!(hosts.clean_up(1201).hosts_archived, 0, "it replicates");
    hooks.data.lock().receiving.now = 0;
    assert_eq!(hosts.clean_up(1201).hosts_archived, 0, "somebody holds it");
    drop(pin);
    assert_eq!(hosts.clean_up(1201).hosts_archived, 1);
    assert_eq!(hooks.take(), ["archiving", "chart removed"]);
    assert!(host.flags().contains(HostFlags::ARCHIVED));
    assert!(host.variables.all().is_empty());
    assert_eq!(
        host.define_chart(&a_chart(), 1).err(),
        Some(DefineError::Closed)
    );
    assert_eq!(host.pin().unwrap().attach(1), Err(HostError::Archived));
    assert_eq!(
        hosts.clean_up(9000),
        CleanupReport::default(),
        "it has retention"
    );

    let pin = hosts.define_host(&spec, 9000).unwrap();
    assert!(Arc::ptr_eq(&pin, &host));
    assert_eq!(hooks.take(), ["revived"]);
    pin.attach(9000).unwrap();
    assert!(pin.define_chart(&a_chart(), 9000).is_ok());
}

#[test]
fn empty_and_ephemeral_hosts_are_deleted() {
    let hooks = Arc::new(Daemon::default());
    let (hosts, local, engine) = daemon(hooks.clone());
    let spec = host_spec(CHILD, "child", std::slice::from_ref(&engine));
    // nobody ever attached
    drop(hosts.define_host(&spec, 1000).unwrap());
    assert_eq!(hosts.clean_up(1201).hosts_archived, 1);
    assert_eq!(hosts.clean_up(1202).hosts_deleted, 1);
    assert!(hosts.all().len() == 1 && hosts.by_guid(&machine_guid(CHILD).unwrap()).is_none());
    assert_eq!(hooks.take().last().unwrap(), "removed false");

    *hooks.data.lock() = known_data();
    let pin = hosts.define_host(&spec, 1000).unwrap();
    pin.set_ephemeral(true);
    assert_eq!(pin.labels().get("_is_ephemeral").unwrap().as_str(), "true");
    drop(pin);
    assert_eq!(hosts.clean_up(1300).hosts_deleted, 0);
    assert_eq!(hosts.clean_up(1301).hosts_deleted, 1);

    let pin = hosts.define_host(&spec, 1000).unwrap();
    assert_eq!(hosts.remove_host(&pin), Err(HostError::Busy));
    let id = pin.attach(1000).unwrap();
    assert_eq!(hosts.remove_host(&pin), Err(HostError::Online));
    pin.detach(id, 1001);
    let host = Arc::clone(&pin);
    drop(pin);
    assert_eq!(hosts.remove_host(&host), Ok(()));
    assert_eq!(hosts.remove_host(&local), Err(HostError::Local));
    assert!(host.pin().is_none());
}

#[test]
fn the_cleanup_does_not_wait_for_a_locked_chart() {
    nd_test::in_time("the host", || {
        let (hosts, _, engine) = daemon(Arc::new(()));
        let spec = host_spec(CHILD, "child", &[engine]);
        let pin = hosts.define_host(&spec, 1000).unwrap();
        let id = pin.attach(1000).unwrap();
        let used = pin.define_chart(&a_chart(), 1000).unwrap();
        let other = ChartSpec {
            id: "other",
            ..a_chart()
        };
        let free = pin.define_chart(&other, 1000).unwrap();
        pin.detach(id, 1000);
        let host = Arc::clone(&pin);
        drop(pin);
        let is_obsolete = |chart: &Chart| chart.flags().contains(ChartFlags::OBSOLETE);

        let locked = used.lock_collection();
        assert_eq!(hosts.clean_up(1101).hosts_archived, 0);
        assert!(!is_obsolete(&used) && is_obsolete(&free));
        assert_eq!(hosts.clean_up(5000).hosts_archived, 0, "it is in use");
        assert_eq!(hosts.remove_host(&host), Err(HostError::Busy));
        drop(hosts.define_host(&spec, 5000).unwrap());
        drop(locked);
        assert_eq!(hosts.clean_up(5000).hosts_archived, 1);
        assert!(is_obsolete(&used) && host.charts().is_empty());
    });
}

#[test]
fn the_report_estimates_retention() {
    let report = |statistics| {
        let engine = Arc::new(Engine {
            statistics,
            ..Engine::default()
        });
        let hosts = Hosts::new(settings(), Arc::new(()));
        hosts
            .define_localhost(&host_spec(LOCAL, "", &[engine]), 1)
            .unwrap();
        hosts.retention_report(1_000_000)[0]
    };
    let day = 86400;
    let used = TierStatistics {
        disk_used: 25,
        disk_max: 100,
        first_time: Some(1_000_000 - 10 * day),
        ..TierStatistics::default()
    };
    let tier = report(used);
    assert_eq!((tier.retention, tier.disk_percent), (10 * day, 25.0));
    assert_eq!(
        tier.limits.unwrap(),
        TierLimits {
            requested: 0,
            expected: 40 * day
        }
    );
    let tier = report(TierStatistics {
        max_retention: Some(14 * day),
        ..used
    });
    assert_eq!(tier.limits.unwrap().expected, 14 * day);
    // unlimited: what the disk can still take counts
    let tier = report(TierStatistics {
        disk_max: 0,
        disk_free: u64::MAX / 2,
        ..used
    });
    assert_eq!(tier.limits.unwrap().expected, 25 * 365 * day);
    assert_eq!(report(TierStatistics::default()).limits, None);
    assert_eq!(TierReport::text(61 * day + 1), "2mo2d");
    assert_eq!(TierReport::text(2 * day - 1), "2d");
    assert_eq!(TierReport::text(61), "2m");
}
