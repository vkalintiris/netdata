// SPDX-License-Identifier: GPL-3.0-or-later

use nd_cloud::proto::{StartAlarmStreaming, StopStreamingContexts};
use nd_functions::{
    Access, Definition, Functions, Invocation, Limits, Origin, Provider, Responder,
};
use nd_model::{ChartSpec, DimensionSpec, SlotId};
use netdata_health_engine::cloud::Request;

use super::*;

#[test]
fn contexts_are_checked_and_stopped() {
    let world = World::known(claim(1));
    world.contexts.stops.lock().clear();
    world.check(claim(1), id(1), 4);
    world.check(claim(1), id(1), 5);
    world.pass_time(100);
    assert_eq!(*world.contexts.checks.lock(), [(LOCAL, Some(5))]);
    assert_eq!(world.nodes.contexts_state(), nd_contexts::Cloud::Online);

    world.nodes.send_contexts(&LOCAL, &[], 9);
    world.nodes.send_context_updates(&LOCAL, &[], 10);
    assert_eq!(world.take().len(), 2);

    // Cloud is slow: it gets everything when it reads again
    *world.wire.refuses.lock() = Some(SendError::Busy);
    world.nodes.send_context_updates(&LOCAL, &[], 11);
    world.wire.is_backed_up.store(true, SeqCst);
    world.pass_time(10_000);
    assert_eq!(world.contexts.checks.lock().len(), 1);
    *world.wire.refuses.lock() = None;
    world.wire.is_backed_up.store(false, SeqCst);
    world.pass_time(2000);
    assert_eq!(world.contexts.checks.lock().last(), Some(&(LOCAL, None)));

    // never again when it is too big
    *world.wire.refuses.lock() = Some(SendError::TooBig);
    world.nodes.send_contexts(&LOCAL, &[], 9);
    world.pass_time(5000);
    assert_eq!(world.contexts.checks.lock().len(), 2);
    *world.wire.refuses.lock() = None;

    let stop = StopStreamingContexts {
        claim_id: claim(1).to_string(),
        node_id: id(1).to_string(),
    };
    world.nodes.obey(Inbound::StopStreamingContexts(stop));
    assert!(world.contexts.stops.lock().remove(&LOCAL));

    // a new connection, although nobody saw that the old one was gone
    world.connect();
    world.check(claim(1), id(1), 6);
    assert!(world.contexts.stops.lock().contains(&LOCAL));
    world.pass_time(100);
    assert_eq!(world.contexts.checks.lock().last(), Some(&(LOCAL, Some(6))));

    world.disconnect();
    assert_eq!(world.nodes.contexts_state(), nd_contexts::Cloud::Offline);
}

#[test]
fn alerts_go_to_health() {
    let world = World::known(claim(1));
    let start = || {
        Inbound::StartAlarmStreaming(StartAlarmStreaming {
            node_id: id(1).to_string(),
            version: 3,
            resets: false,
        })
    };
    world.nodes.obey(start());
    let wanted = Request::Stream {
        node: id(1).to_string(),
        version: 3,
    };
    assert_eq!(*world.alerts.0.lock(), [wanted]);
    world.wire.is_limited.store(true, SeqCst);
    world.nodes.obey(start());
    assert_eq!(world.alerts.0.lock().len(), 1);
}

#[test]
fn users_see_the_alerts_and_the_abilities_of_this_agent() {
    let world = World::known(claim(1));
    let report = &world.nodes.nodes()[0];
    assert_eq!(report.alerts.unwrap().alerts, 2);
    assert!(report.local && !report.receiver_connected);
    let capabilities = world.nodes.capabilities();
    assert!(capabilities.health_enabled && capabilities.ml_enabled && capabilities.ml_capable);
}

#[test]
fn the_license_manager_gets_no_data() {
    let world = World::new(Some(claim(1)), true);
    world.local.node_id.store(Some(Arc::new(id(1))));
    world.wire.is_limited.store(true, SeqCst);
    world.connect();
    world.nodes.obey(Inbound::SendNodeInstances);
    world.check(claim(1), id(1), 4);
    world.pass_time(120_000);
    let sent = world.take();
    assert!(
        matches!(sent[..], [Sent::State { live: true, .. }]),
        "{sent:?}"
    );
    assert_eq!(*world.contexts.checks.lock(), []);
}

struct Nobody;

impl Provider for Nobody {
    fn start(&self, _: Invocation, _: Responder) {}
}

#[test]
fn functions_go_out_when_they_changed() {
    let world = World::known(claim(1));
    let functions = Functions::new(Limits::default()).host(());
    world.local.slots.set(SlotId::Functions, functions.clone());
    let register = |name: &str| {
        functions.register(
            Origin::Plugin,
            Definition {
                name: name.as_bytes(),
                help: b"help",
                tags: b"top",
                timeout_s: 10,
                priority: 0,
                version: 1,
                access: Access::ANY,
            },
            Arc::new(Nobody),
        );
        world.nodes.functions_changed(&world.local);
    };
    let manifest = |names: &[&str]| {
        let names = names.iter().map(|name| (*name).into()).collect();
        Sent::Manifest(id(1), names)
    };
    register("one");
    world.pass_time(20_000);
    register("two");
    world.pass_time(9000);
    assert_eq!(world.take(), []);
    world.pass_time(2000);
    assert_eq!(world.take(), [manifest(&["one", "two"])]);
    // the same again
    register("two");
    world.pass_time(60_000);
    assert_eq!(world.take(), []);
    // but a new connection may have lost it
    world.connect();
    world.nodes.functions_changed(&world.local);
    world.pass_time(60_000);
    assert_eq!(world.take(), [manifest(&["one", "two"])]);

    world.wire.has_old_cloud.store(true, SeqCst);
    register("three");
    world.pass_time(60_000);
    assert_eq!(world.take(), []);
}

#[test]
fn collectors_are_named_once() {
    let world = World::known(claim(1));
    for (chart, plugin) in [("a", "z.plugin"), ("b", "p.plugin"), ("c", "p.plugin")] {
        let spec = ChartSpec {
            type_id: "t",
            id: chart,
            name: "",
            title: "Title",
            units: "x",
            family: "f",
            context: "t.x",
            plugin,
            module: "m",
            priority: 77,
            update_every: 1,
            chart_type: nd_base::ChartType::Line,
            obsolete: false,
            hidden: false,
            store_first: false,
        };
        let chart = world.local.define_chart(&spec, 1000).unwrap();
        let dimension = DimensionSpec {
            id: "one",
            ..DimensionSpec::default()
        };
        chart.define_dimension(&dimension, 1000).unwrap();
    }
    world.nodes.host_changed(&world.local);
    world.pass_time(40_000);
    let pair = |plugin: &str| (plugin.to_string(), "m".to_string());
    let wanted = Sent::Collectors(id(1), vec![pair("p.plugin"), pair("z.plugin")]);
    assert!(world.take().contains(&wanted));
}
