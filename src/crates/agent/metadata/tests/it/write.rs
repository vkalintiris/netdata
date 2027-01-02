// SPDX-License-Identifier: GPL-3.0-or-later
//! What a batch of writes does to the stored rows.

use std::ops::ControlFlow;

use nd_base::ChartType;
use nd_metadata::{AgentEvent, Context, Error, Write};
use uuid::Uuid;

use crate::support::{
    CHILD, Engine, PARENT, empty, from_c, label, stored_chart, stored_dimension, stored_host,
};

/// The chart that has the identity now is where it is loaded from.
#[test]
fn a_dimension_that_another_chart_has_now_is_stored_under_that() {
    let daemon = from_c();
    daemon.apply(&[
        stored_host(PARENT, 0),
        stored_chart(1001, PARENT),
        stored_chart(1002, PARENT),
        stored_dimension(9001, 1001),
    ]);
    daemon.apply(&[stored_dimension(9001, 1002)]);
    let charts: Vec<_> = daemon
        .dimensions(PARENT)
        .iter()
        .filter(|d| d.id == Uuid::from_u128(9001))
        .map(|d| d.chart)
        .collect();
    assert_eq!(charts, [Uuid::from_u128(1002)]);
}

#[test]
fn contexts_are_stored_and_deleted() {
    let daemon = empty();
    let context = Context {
        id: "disk.io".into(),
        version: 1_700_000_100,
        title: "Title".into(),
        chart_type: ChartType::Heatmap,
        units: "KiB/s".into(),
        family: None,
        priority: 200,
        first_time: 1_700_000_000,
        last_time: 1_700_000_100,
        deleted: false,
    };
    let store = Write::Context {
        host: CHILD,
        context: Box::new(context.clone()),
    };
    daemon.apply(std::slice::from_ref(&store));
    assert_eq!(daemon.contexts(CHILD), [context]);
    daemon.apply(&[Write::DeleteContext {
        host: CHILD,
        context: "disk.io".into(),
    }]);
    assert!(daemon.contexts(CHILD).is_empty());
    assert_eq!(daemon.count("SELECT count(*) FROM ctx_metadata_cleanup"), 1);
}

#[test]
fn node_and_claim_ids_are_stored_and_invalidated() {
    let daemon = empty();
    let (claim, node) = (Uuid::from_u128(1), Uuid::from_u128(2));
    daemon.apply(&[
        stored_host(PARENT, 0),
        stored_host(CHILD, 1),
        Write::ClaimId {
            host: PARENT,
            claim_id: Some(claim),
        },
        Write::NodeId {
            host: CHILD,
            node_id: Some(node),
        },
    ]);
    let reader = daemon.reader();
    assert_eq!(reader.claim_id(PARENT).unwrap(), Some(claim));
    assert_eq!(reader.node_id(CHILD).unwrap(), Some(node));
    let mut nodes = Vec::new();
    reader
        .for_each_node_id(|host, node| {
            nodes.push((host, node));
            ControlFlow::Continue(())
        })
        .unwrap();
    assert_eq!(nodes, [(CHILD, node)]);

    let invalidate = |claim_id| Write::InvalidateNodeIds {
        host: PARENT,
        claim_id,
    };
    daemon.apply(&[invalidate(Some(claim))]);
    assert_eq!(daemon.reader().node_id(CHILD).unwrap(), Some(node));
    daemon.apply(&[invalidate(Some(Uuid::from_u128(3)))]);
    assert_eq!(daemon.reader().node_id(CHILD).unwrap(), None);
}

#[test]
fn the_median_of_an_agent_event_leaves_out_pruned_ones() {
    let daemon = empty();
    let event = |value| Write::AgentEvent {
        kind: AgentEvent::ShutdownTime,
        version: "v2".into(),
        value,
    };
    daemon.apply(&[event(10), event(1000), event(30), event(20)]);
    let median = || {
        daemon
            .reader()
            .agent_event_median(AgentEvent::ShutdownTime)
            .unwrap()
    };
    assert_eq!(median(), Some(25));
    daemon
        .meta
        .lock()
        .unwrap()
        .execute_batch("UPDATE agent_event_log SET date_created = 1 WHERE value > 20")
        .unwrap();
    daemon.apply(&[Write::PruneAgentEvents]);
    assert_eq!(median(), Some(15));
}

#[test]
fn a_dimension_goes_only_without_data() {
    let daemon = empty();
    let id = Uuid::from_u128(70);
    daemon.apply(&[
        stored_chart(7, CHILD),
        stored_dimension(70, 7),
        Write::ChartLabels {
            chart: Uuid::from_u128(7),
            labels: vec![label("a", "1")],
        },
    ]);
    let delete = [Write::DeleteDimension(id)];
    daemon.apply(&delete);
    assert_eq!(daemon.count("SELECT count(*) FROM dimension"), 1);

    let engine = Engine {
        none_at_all: true,
        ..Engine::default()
    };
    daemon.store.apply(&delete, &engine).unwrap();
    // with the last dimension go the chart and its labels
    for table in ["dimension", "chart", "chart_label"] {
        assert_eq!(daemon.count(&format!("SELECT count(*) FROM {table}")), 0);
    }
}

#[test]
fn a_failed_batch_stores_nothing_and_can_be_repeated() {
    let daemon = empty();
    let run = |sql: &str| {
        daemon.meta.lock().unwrap().execute_batch(sql).unwrap();
    };
    run("CREATE TRIGGER refuse BEFORE INSERT ON dimension BEGIN SELECT raise(ABORT, 'no'); END");
    let batch = [stored_chart(7, CHILD), stored_dimension(70, 7)];
    let failed = daemon.store.apply(&batch, &Engine::default());
    assert!(matches!(failed, Err(Error::Sqlite(_))));
    assert_eq!(daemon.count("SELECT count(*) FROM chart"), 0);
    run("DROP TRIGGER refuse");
    daemon.apply(&batch);
    assert_eq!(daemon.count("SELECT count(*) FROM dimension"), 1);
}

#[test]
fn a_dimension_without_its_chart_is_refused() {
    let daemon = empty();
    let chart = Uuid::from_u128(7);
    daemon.apply(&[stored_chart(7, CHILD), stored_dimension(70, 7)]);
    // the last dimension takes the chart with it
    let engine = Engine {
        none_at_all: true,
        ..Engine::default()
    };
    let delete = [Write::DeleteDimension(Uuid::from_u128(70))];
    daemon.store.apply(&delete, &engine).unwrap();

    let refused = daemon
        .store
        .apply(&[stored_host(CHILD, 1), stored_dimension(71, 7)], &engine);
    assert!(
        matches!(refused, Err(Error::MissingChart { chart: c, dimension })
            if c == chart && dimension == Uuid::from_u128(71)),
        "{refused:?}"
    );
    assert_eq!(daemon.count("SELECT count(*) FROM dimension"), 0);
    assert_eq!(daemon.count("SELECT count(*) FROM host"), 0);

    // the chart after its dimension is too late
    let late = [stored_dimension(71, 7), stored_chart(7, CHILD)];
    assert!(daemon.store.apply(&late, &engine).is_err());
    daemon.apply(&[stored_chart(7, CHILD), stored_dimension(71, 7)]);
    // and an update of a stored dimension passes
    daemon.apply(&[stored_dimension(71, 7)]);
    assert_eq!(daemon.dimensions(CHILD).len(), 1);
}
