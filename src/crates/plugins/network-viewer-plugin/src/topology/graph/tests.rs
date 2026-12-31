// SPDX-License-Identifier: GPL-3.0-or-later

use std::sync::Arc;
use user_names::Names;

use super::*;
use crate::{
    cgroup::{Cgroup, Orchestrator, Status},
    functions::placements,
    samples::{OWN_NAMESPACE, Sample, sockets},
};

/// A link by the names of its actors, with its type, its state and its sockets.
type ShownLink = (String, String, &'static str, &'static str, u64);

#[derive(Debug, PartialEq)]
struct Shown {
    actors: Vec<(String, &'static str, u64)>,
    links: Vec<ShownLink>,
    ports: Vec<(String, u16, u64)>,
    points: Vec<(String, String)>,
    claims: Vec<(String, String)>,
}

impl Shown {
    fn of(graph: &Graph<'_>) -> Self {
        let name = |index: usize| graph.actors[index].display_name.clone();
        let correlated = |rows: &[Correlation]| {
            rows.iter()
                .map(|row| (name(row.actor), row.address.to_string()))
                .collect()
        };
        let link = |link: &Link| {
            let key = link.key;
            let ends = (name(key.client), name(key.server));
            (
                ends.0,
                ends.1,
                key.kind.id(),
                key.state,
                link.totals.sockets,
            )
        };
        let actors = graph.actors.iter();
        let ports = graph.ports.iter();
        Self {
            actors: actors
                .map(|actor| (actor.display_name.clone(), actor.kind, actor.sockets))
                .collect(),
            links: graph.links.iter().map(link).collect(),
            ports: ports
                .map(|port| (name(port.actor), port.port, port.sockets))
                .collect(),
            points: correlated(&graph.points),
            claims: correlated(&graph.claims),
        }
    }
    /// Without the links of this host to its processes.
    fn connections(&self) -> Vec<ShownLink> {
        let links = self.links.iter().filter(|link| link.2 != "ownership");
        links.cloned().collect()
    }
}

fn cgroups() -> Cgroups {
    let session = |number: u32| Cgroup {
        status: Status::Known,
        orchestrator: Orchestrator::Systemd,
        path: format!("/user.slice/user-1000.slice/session-{number}.scope"),
        name: format!("session-{number}"),
        labels: vec![("team".into(), "blue".into())],
    };
    HashMap::from([(10, Arc::new(session(1))), (11, Arc::new(session(2)))])
}

fn with_graph<R>(samples: Vec<Sample>, words: &[&str], see: impl FnOnce(&Graph<'_>) -> R) -> R {
    let words: Vec<_> = words.iter().map(|word| (*word).to_owned()).collect();
    let options = Options::parse(&words, None).unwrap();
    let limits = Limits::new(None);
    let sockets = sockets(samples);
    let users = Names::with([(1000, "someone")]);
    let cgroups = cgroups();
    let selected = options.directions;
    let activity = Activity::of(&sockets, OWN_NAMESPACE, selected, &users, &limits).unwrap();
    let placements = placements(&sockets, &cgroups, &users);
    let host = Host {
        name: "box".into(),
        machine_guid: String::new(),
    };
    let graph = Graph::of(&Input {
        activity: &activity,
        placements: &placements,
        cgroups: &cgroups,
        host: &host,
        options: &options,
        limits: &limits,
    });
    see(&graph.unwrap())
}

fn shown(samples: Vec<Sample>, words: &[&str]) -> Shown {
    with_graph(samples, words, Shown::of)
}

fn actors(shown: &Shown) -> Vec<(&str, &str, u64)> {
    let actors = shown.actors.iter();
    actors.map(|(name, kind, n)| (&**name, *kind, *n)).collect()
}

fn link(client: &str, server: &str, kind: &'static str, sockets: u64) -> ShownLink {
    (client.into(), server.into(), kind, "established", sockets)
}

#[test]
fn processes_are_grouped_as_asked() {
    let samples = || {
        vec![
            Sample::tcp("web", 10).listening("0.0.0.0:80"),
            Sample::tcp("web", 11).inbound("192.0.2.1:80", "198.51.100.7:5000"),
            Sample::tcp("ssh", 12).outbound("192.0.2.1:5001", "198.51.100.7:22"),
        ]
    };
    let of = |word| shown(samples(), &[word]);
    let peer = ("198.51.100.7", "endpoint", 2);
    let this = ("box", "self", 3);
    assert_eq!(
        actors(&of("group_by:process_name")),
        [this, ("web", "process", 2), ("ssh", "process", 1), peer]
    );
    assert_eq!(
        actors(&of("group_by:pid")),
        [
            this,
            ("web[10]", "process", 1),
            ("web[11]", "process", 1),
            ("ssh[12]", "process", 1),
            peer
        ]
    );
    // both have the session of the same user
    assert_eq!(
        actors(&of("group_by:container")),
        [
            this,
            ("someone", "user", 2),
            ("ssh", "process_group", 1),
            peer
        ]
    );
}

#[test]
fn links_go_from_the_client_to_the_server() {
    let web = Sample::tcp("web", 1);
    let graph = shown(
        vec![
            web.listening("0.0.0.0:80"),
            web.inbound("192.0.2.1:80", "198.51.100.7:5000"),
            web.inbound("192.0.2.1:80", "198.51.100.7:5001"),
            web.outbound("192.0.2.1:6000", "198.51.100.9:5432"),
        ],
        &[],
    );
    assert_eq!(
        graph.links,
        [
            ("box".into(), "web".into(), "ownership", "active", 4),
            link("198.51.100.7", "web", "endpoint_socket", 2),
            link("web", "198.51.100.9", "endpoint_socket", 1),
        ]
    );
    // the port of the server, and that of the connection that it makes
    assert_eq!(
        graph.ports,
        [("web".into(), 80, 2), ("web".into(), 6000, 1)]
    );
}

/// Where a point of one host is a claim of another, the Cloud joins them.
#[test]
fn own_addresses_are_claims_and_others_are_points() {
    let server = Sample::tcp("web", 1);
    let client = Sample::tcp("curl", 2);
    // a server for IPv4 and IPv6 sees its clients as addresses of IPv6
    let here = shown(
        vec![server.inbound("[::ffff:192.0.2.1]:80", "[::ffff:192.0.2.2]:5000")],
        &[],
    );
    let there = shown(vec![client.outbound("192.0.2.2:5000", "192.0.2.1:80")], &[]);
    let row = |actor: &str, address: &str| vec![(actor.to_owned(), address.to_owned())];
    // and other versions of Netdata write them so
    let both = |actor: &str, address: &str| {
        let mut rows = row(actor, address);
        rows.extend(row(
            actor,
            &format!("[::ffff:{}", address.replace(':', "]:")),
        ));
        rows
    };
    assert_eq!(here.claims, both("web", "192.0.2.1:80"));
    assert_eq!(here.points, both("192.0.2.2", "192.0.2.2:5000"));
    assert_eq!(
        here.connections(),
        [link("192.0.2.2", "web", "endpoint_socket", 1)]
    );
    assert_eq!(there.claims, row("curl", "192.0.2.2:5000"));
    assert_eq!(there.points, row("192.0.2.1", "192.0.2.1:80"));
}

#[test]
fn a_connection_within_the_host_has_two_processes() {
    let samples = || {
        vec![
            Sample::tcp("db", 1).listening("0.0.0.0:5432"),
            Sample::tcp("db", 2).local_inbound("192.0.2.1:5432", "192.0.2.1:6000"),
            Sample::tcp("app", 3).local_outbound("192.0.2.1:6000", "192.0.2.1:5432"),
        ]
    };
    // each side is a socket
    let graph = shown(samples(), &["group_by:pid"]);
    assert_eq!(graph.connections(), [link("app[3]", "db[2]", "socket", 2)]);
    assert!(graph.points.is_empty());
    assert_eq!(graph.claims.len(), 2);
    // one side is enough
    let graph = shown(samples(), &["sockets:outbound"]);
    assert_eq!(actors(&graph), [("box", "self", 3), ("app", "process", 1)]);
    let graph = shown(samples(), &["sockets:outbound,listening"]);
    assert_eq!(graph.connections(), [link("app", "db", "socket", 1)]);
}

/// As with a server whose workers are not the process that listens.
#[test]
fn a_connection_ends_at_the_listener_when_the_accepted_socket_is_not_selected() {
    let samples = vec![
        Sample::tcp("web", 10).listening("127.0.0.1:80"),
        Sample::tcp("worker", 11).local_inbound("127.0.0.1:80", "127.0.0.1:6000"),
        Sample::tcp("curl", 20).local_outbound("127.0.0.1:6000", "127.0.0.1:80"),
    ];
    let shown = shown(samples, &["sockets:listening,outbound"]);
    assert_eq!(shown.connections(), [link("curl", "web", "socket", 1)]);
}

#[test]
fn a_process_that_calls_itself_is_shown_once() {
    let app = Sample::tcp("app", 1);
    let samples = vec![
        app.local_outbound("127.0.0.1:6000", "127.0.0.1:80"),
        app.local_inbound("127.0.0.1:80", "127.0.0.1:6000"),
    ];
    with_graph(samples, &["detailed"], |graph| {
        let shown = Shown::of(graph);
        assert_eq!(shown.connections(), [link("app", "app", "socket", 2)]);
        assert_eq!((graph.points.len(), graph.evidence.len()), (0, 1));
        let mut ports = shown.ports;
        ports.sort_unstable();
        assert_eq!(ports, [("app".into(), 80, 2), ("app".into(), 6000, 2)]);
    });
}

/// An address is found to be one of this host only when the last socket is read.
#[test]
fn an_address_of_this_host_is_no_endpoint() {
    let graph = shown(
        vec![
            Sample::tcp("app", 1).outbound("192.0.2.1:6000", "192.0.2.9:80"),
            Sample::tcp("web", 2).listening("192.0.2.9:80"),
        ],
        &[],
    );
    assert_eq!(graph.connections(), [link("app", "web", "socket", 1)]);
    assert_eq!(graph.actors.len(), 3);
}

#[test]
fn a_connection_to_nobody_known_has_no_link() {
    let app = Sample::tcp("app", 1);
    let graph = shown(
        vec![
            app.local_outbound("127.0.0.1:6000", "127.0.0.1:80"),
            app.udp().listening("0.0.0.0:53"),
        ],
        &[],
    );
    assert!(graph.connections().is_empty() && graph.claims.is_empty());
    assert_eq!(actors(&graph), [("box", "self", 2), ("app", "process", 2)]);
}

#[test]
fn details_replace_the_table_of_connections() {
    let web = Sample::tcp("web", 1);
    let samples = || {
        vec![
            web.inbound("192.0.2.1:80", "198.51.100.7:5000")
                .measured(20, 1),
            web.inbound("192.0.2.1:80", "198.51.100.7:5001")
                .measured(30, 2),
        ]
    };
    let totals = Totals {
        sockets: 2,
        retransmissions: 3,
        rtt: 30,
        receive_rtt: 60,
    };
    with_graph(samples(), &["aggregated"], |graph| {
        assert_eq!((graph.connections.len(), graph.evidence.len()), (1, 0));
        assert_eq!(graph.connections[0].totals, totals);
    });
    with_graph(samples(), &["detailed"], |graph| {
        assert_eq!((graph.connections.len(), graph.evidence.len()), (0, 2));
        assert_eq!(graph.links[1].totals, totals);
        assert_eq!(graph.links[1].evidence, 2);
        assert!(graph.evidence.iter().all(|row| row.link == 1));
    });
}

#[test]
fn processes_without_a_pid_are_in_no_table() {
    let nobody = Sample::tcp("", 0).of_user(None);
    let samples = vec![nobody.inbound("192.0.2.1:22", "198.51.100.7:5000")];
    with_graph(samples, &["group_by:pid"], |graph| {
        assert_eq!(graph.actors[1].display_name, "[unknown][0]");
        assert_eq!(graph.actors[1].id, "process:box|pid=0|uid=4294967295|ns=1");
        assert!(graph.processes.is_empty() && graph.cgroups.is_empty());
        let keys: Vec<_> = graph.labels.iter().map(|label| &*label.key).collect();
        assert!(!keys.contains(&"uid") && !keys.contains(&"cgroup_status"));
    });
}

#[test]
fn an_actor_has_the_labels_of_all_its_processes() {
    let samples = vec![
        Sample::tcp("web", 10).listening("0.0.0.0:80"),
        Sample::tcp("sh", 11).listening("0.0.0.0:81"),
    ];
    with_graph(samples, &["group_by:container", "labels:*"], |graph| {
        let values = |key: &str| -> Vec<(&str, &str, &str)> {
            let labels = graph.labels.iter();
            labels
                .filter(|label| label.actor == 1 && label.key == key)
                .map(|label| (&*label.value, label.source, label.kind.id()))
                .collect()
        };
        let ours = "network-connections";
        assert_eq!(
            values("process"),
            [("web", ours, "attribute"), ("sh", ours, "attribute")]
        );
        assert_eq!(values("container_name"), [("someone", ours, "identity")]);
        assert_eq!(values("team"), [("blue", "cgroups", "label")]);
        assert_eq!(values("socket_count"), [("2", ours, "metric")]);
        assert_eq!(graph.label_keys["user"], ["team"]);
        assert_eq!((graph.processes.len(), graph.cgroups.len()), (2, 2));
    });
}

#[test]
fn each_answer_has_the_same_order() {
    let samples = || {
        let web = Sample::tcp("web", 7);
        vec![
            web.inbound("192.0.2.1:80", "198.51.100.7:5000"),
            web.inbound("192.0.2.1:80", "198.51.100.8:5000"),
            Sample::tcp("ssh", 5).inbound("192.0.2.1:22", "198.51.100.9:5000"),
            Sample::tcp("", 0).inbound("192.0.2.1:23", "198.51.100.9:5001"),
        ]
    };
    let mut turned = samples();
    turned.reverse();
    let graph = shown(samples(), &[]);
    assert_eq!(graph, shown(turned, &[]));
    let names: Vec<_> = graph.actors.iter().map(|actor| &*actor.0).collect();
    // those without a name come last
    assert_eq!(names[1..4], ["ssh", "web", "[unknown]"]);
}
