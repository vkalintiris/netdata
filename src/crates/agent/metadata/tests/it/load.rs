// SPDX-License-Identifier: GPL-3.0-or-later
//! What a start reads back, also from databases that the C daemon wrote.

use std::ops::ControlFlow;

use nd_base::{Algorithm, ChartType, DbMode};
use nd_metadata::{AgentEvent, Host, Label, LoadPolicy, Write};
use uuid::Uuid;

use crate::support::{
    ANY_TIME, CHILD, PARENT, empty, from_c, host, label, stored_chart, stored_dimension,
    stored_host,
};

#[test]
fn what_the_c_daemon_stored_is_loaded() {
    let daemon = from_c();
    daemon.apply(&[Write::MachineGuidChanged(PARENT)]);

    let (hosts, loaded) = daemon.hosts(ANY_TIME);
    assert_eq!((loaded.hosts, loaded.skipped), (1, 0));
    let child = &hosts[0];
    assert_eq!(
        child.host,
        Host {
            id: CHILD,
            hostname: "fixture-child".into(),
            registry_hostname: "fixture-child".into(),
            update_every: 1,
            os: "linux".into(),
            timezone: "Etc/UTC".into(),
            hops: 1,
            memory_mode: DbMode::DbEngine,
            abbrev_timezone: "UTC".into(),
            utc_offset: 0,
            program_name: "netdata".into(),
            program_version: "v2.13.0-2773-g5e09cda807".into(),
            history_entries: 0,
            health_enabled: false,
            last_connected: 1_798_569_824,
        }
    );
    assert_eq!(child.system_info.len(), 27);
    assert!(
        child
            .system_info
            .contains(&("NETDATA_HOST_OS_NAME".into(), "Fixture Linux".into()))
    );
    assert!(child.labels.contains(&label("rack", "r1")));
    assert!(child.labels.contains(&Label {
        name: "_aclk_available".into(),
        value: "true".into(),
        source: 9
    }));
    assert_eq!((child.node_id, child.ephemeral), (None, false));

    let charts = daemon.charts(CHILD);
    assert_eq!(charts.len(), 2);
    let alpha = &charts[0];
    assert_eq!(alpha.chart_id, "fixture.alpha");
    assert_eq!(alpha.name.as_deref(), Some("alpha_name"));
    assert_eq!(
        (alpha.context.as_str(), alpha.units.as_str()),
        ("fixture.alpha", "items/s")
    );
    assert_eq!((alpha.priority, alpha.update_every), (1000, 1));
    assert_eq!(alpha.chart_type, ChartType::Area);
    assert_eq!(charts[1].name, None);
    assert_eq!(charts[1].chart_type, ChartType::Stacked);

    let dimensions = daemon.dimensions(CHILD);
    let ids: Vec<_> = dimensions.iter().map(|d| &*d.dimension_id).collect();
    assert_eq!(ids, ["in", "out", "secret", "used", "free"]);
    assert_eq!(dimensions[1].name, "sent");
    assert_eq!(dimensions[0].algorithm, Algorithm::Incremental);
    assert_eq!(dimensions[3].algorithm, Algorithm::PercentOfAbsoluteRow);
    assert!(dimensions[2].hidden && !dimensions[1].hidden);
    assert_eq!(dimensions[0].chart, alpha.id);
    assert_eq!(
        dimensions[0].id,
        Uuid::from_u128(0x4aa94dc2_e84e_422d_bba7_a3feff5cd870)
    );

    let reader = daemon.reader();
    let mut labels = reader.chart_labels(alpha.id).unwrap();
    labels.sort_by(|a, b| a.name.cmp(&b.name));
    let names: Vec<_> = labels.iter().map(|l| (&*l.name, l.source)).collect();
    assert_eq!(
        names,
        [
            ("_collect_module", 1),
            ("_collect_plugin", 1),
            ("color", 1),
            ("shape", 2)
        ]
    );
    let mut all = 0;
    reader
        .for_each_dimension_id(|_| {
            all += 1;
            ControlFlow::Continue(())
        })
        .unwrap();
    assert_eq!(all, 10);
    assert_eq!(
        reader.agent_event_median(AgentEvent::StartTime).unwrap(),
        Some(3_819_618)
    );
    assert_eq!(
        reader.agent_event_median(AgentEvent::ShutdownTime).unwrap(),
        None
    );
    assert_eq!(reader.node_id(CHILD).unwrap(), None);
    assert_eq!(reader.host_ids(Some("fixture-child")).unwrap(), [CHILD]);
    assert_eq!(reader.host_ids(None).unwrap().len(), 2);
}

#[test]
fn hosts_charts_and_dimensions_come_back() {
    let daemon = empty();
    let mut info = vec![(
        "NETDATA_SYSTEM_ARCHITECTURE".to_string(),
        Some("x86_64".to_string()),
    )];
    info.push(("NETDATA_SYSTEM_CONTAINER".into(), None));
    let batch = [
        stored_host(CHILD, 1),
        Write::SystemInfo {
            host: CHILD,
            values: info,
        },
        Write::HostLabels {
            host: CHILD,
            labels: vec![label("a", "1"), label("b", "2")],
        },
        stored_chart(7, CHILD),
        stored_dimension(70, 7),
        Write::ChartLabels {
            chart: Uuid::from_u128(7),
            labels: vec![label("old", "x"), label("kept", "y")],
        },
    ];
    daemon.apply(&batch);
    // a batch can be repeated
    daemon.apply(&batch);

    let (hosts, _) = daemon.hosts(ANY_TIME);
    assert_eq!(hosts[0].host, host(CHILD, 1));
    assert_eq!(
        hosts[0].system_info[1],
        ("NETDATA_SYSTEM_CONTAINER".into(), "unknown".into())
    );
    assert_eq!(hosts[0].labels.len(), 2);
    assert_eq!(daemon.charts(CHILD)[0].name, None);
    assert_eq!(daemon.dimensions(CHILD).len(), 1);
    assert_eq!(daemon.count("SELECT count(*) FROM node_instance"), 1);
    assert_eq!(
        daemon.count("SELECT count(*) FROM dimension WHERE options IS NULL"),
        1
    );

    // labels that are not given are gone; marks of a running daemon are not stored
    let mut marked = label("kept", "z");
    marked.source |= 1 << 31;
    daemon.apply(&[
        Write::HostLabels {
            host: CHILD,
            labels: vec![],
        },
        Write::ChartLabels {
            chart: Uuid::from_u128(7),
            labels: vec![marked],
        },
    ]);
    assert!(daemon.hosts(ANY_TIME).0[0].labels.is_empty());
    let labels = daemon.reader().chart_labels(Uuid::from_u128(7)).unwrap();
    assert_eq!(
        labels,
        [Label {
            name: "kept".into(),
            value: "z".into(),
            source: 2
        }]
    );
}

#[test]
fn an_old_ephemeral_host_is_loaded_only_if_cloud_knows_it() {
    let daemon = empty();
    let ephemeral = Write::HostLabel {
        host: CHILD,
        label: label("_is_ephemeral", "true"),
    };
    let node = Write::NodeId {
        host: CHILD,
        node_id: Some(Uuid::from_u128(2)),
    };
    daemon.apply(&[stored_host(CHILD, 1), ephemeral, node]);
    let policy = LoadPolicy {
        now: 1_700_000_000 + 100,
        cleanup_ephemeral_after: 50,
    };
    // Cloud knows it
    assert_eq!(daemon.hosts(policy).1.hosts, 1);

    daemon.apply(&[Write::NodeId {
        host: CHILD,
        node_id: None,
    }]);
    assert_eq!(daemon.hosts(policy).1.skipped, 1);
    assert_eq!(daemon.hosts(ANY_TIME).1.hosts, 1);

    daemon.apply(&[Write::UnregisterNode(CHILD)]);
    assert_eq!(daemon.hosts(ANY_TIME).1.skipped, 1);
}

#[test]
fn a_changed_machine_guid_makes_the_old_host_a_child() {
    let daemon = empty();
    daemon.apply(&[stored_host(CHILD, 0), stored_host(PARENT, 0)]);
    daemon.apply(&[Write::MachineGuidChanged(PARENT)]);
    let (hosts, _) = daemon.hosts(ANY_TIME);
    assert_eq!(hosts.len(), 1);
    assert_eq!((hosts[0].host.id, hosts[0].host.hops), (CHILD, 1));
}
