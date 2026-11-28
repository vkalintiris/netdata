//! The manager, tests 29 to 39 (36 and the setup half of 38 are with the
//! setup tests): managers in one process over loopback TCP, each serving the
//! lab service. An accepting manager is fed by a small listener loop.

use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use tokio::io::AsyncReadExt;

use super::link::{LabClient, echo, relay};
use super::*;
use crate::lab::LabService;
use crate::lab::pb;

const SMALL_GUID: &str = "00000000-0000-4000-8000-00000000000a";
const LARGE_GUID: &str = "00000000-0000-4000-8000-00000000000b";
const OTHER_GUID: &str = "00000000-0000-4000-8000-0000000000ff";

/// Short times, so a test sees several redials within a second.
pub(super) fn quick() -> ManagerConfig {
    ManagerConfig {
        redial_min: Duration::from_millis(20),
        redial_max: Duration::from_millis(200),
        ..ManagerConfig::default()
    }
}

pub(super) fn node(machine_guid: &str) -> LocalNode {
    LocalNode {
        machine_guid: machine_guid.into(),
        hostname: format!("host-{}", &machine_guid[34..]),
    }
}

fn peer(machine_guid: &str) -> PeerNode {
    let LocalNode {
        machine_guid,
        hostname,
    } = node(machine_guid);
    PeerNode {
        machine_guid,
        hostname,
    }
}

/// Admits the nodes that send the test key.
pub(super) struct KeyCheck;

impl Admission for KeyCheck {
    async fn admit(&self, _: &str, _: &str, api_key: &ApiKey, _: &str) -> Result<(), Refusal> {
        match api_key.expose() == KEY {
            true => Ok(()),
            false => Err(Refusal::new("unknown api key")),
        }
    }
}

pub(super) fn manager(machine_guid: &str, config: ManagerConfig) -> Manager {
    Manager::new(
        node(machine_guid),
        LabService::new().services(),
        Arc::new(NoRoutes),
        config,
    )
}

/// A listener loop feeding an accepting manager, one task per connection.
/// Stopping it (or dropping its task) ends the tasks of its connections.
pub(super) struct Listener {
    pub(super) addr: SocketAddr,
    task: tokio::task::JoinHandle<()>,
    arrivals: Arc<AtomicUsize>,
    results: tokio::sync::mpsc::UnboundedReceiver<Result<PeerNode, AdoptError>>,
}

impl Listener {
    pub(super) async fn start(manager: &Manager) -> Listener {
        Listener::start_on(manager, "127.0.0.1:0".parse().unwrap()).await
    }

    async fn start_on(manager: &Manager, addr: SocketAddr) -> Listener {
        let socket = tokio::net::TcpListener::bind(addr).await.unwrap();
        let addr = socket.local_addr().unwrap();
        let arrivals = Arc::new(AtomicUsize::new(0));
        let (results_tx, results) = tokio::sync::mpsc::unbounded_channel();

        let manager = manager.clone();
        let counted = arrivals.clone();
        let task = tokio::spawn(async move {
            let mut connections = tokio::task::JoinSet::new();

            loop {
                let (tcp, _) = socket.accept().await.unwrap();
                counted.fetch_add(1, Ordering::SeqCst);
                let (manager, results_tx) = (manager.clone(), results_tx.clone());
                connections.spawn(async move {
                    let result = manager
                        .accept(tcp, CLIENT_IP, AcceptTls::None, &KeyCheck)
                        .await;
                    let _ = results_tx.send(result);
                });
                while connections.try_join_next().is_some() {}
            }
        });

        Listener {
            addr,
            task,
            arrivals,
            results,
        }
    }

    pub(super) fn arrivals(&self) -> usize {
        self.arrivals.load(Ordering::SeqCst)
    }

    /// The next result of an accepted connection.
    async fn next(&mut self) -> Result<PeerNode, AdoptError> {
        let next = tokio::time::timeout(Duration::from_secs(3), self.results.recv());
        next.await.expect("no connection ended its setup").unwrap()
    }

    /// Stops listening; the port is free when this returns.
    pub(super) async fn stop(self) {
        self.task.abort();
        let _ = self.task.await;
    }
}

pub(super) fn target(addr: SocketAddr, expect: Option<&str>) -> DialTarget {
    DialTarget {
        address: addr,
        tls: DialTls::Off,
        api_key: ApiKey::new(KEY),
        expect: expect.map(str::to_owned),
    }
}

pub(super) fn follow(
    manager: &Manager,
    target: Option<DialTarget>,
) -> tokio::sync::watch::Sender<Option<DialTarget>> {
    let (tx, rx) = tokio::sync::watch::channel(target);
    manager.follow(rx);
    tx
}

/// Waits until the manager's links satisfy `what`; they are returned.
pub(super) async fn until(
    manager: &Manager,
    within: Duration,
    what: impl Fn(&[PeerLink]) -> bool,
) -> Vec<PeerLink> {
    let mut changes = manager.changes();
    let deadline = tokio::time::Instant::now() + within;

    loop {
        let links = manager.links();
        if what(&links) {
            return links;
        }
        let changed = tokio::time::timeout_at(deadline, changes.changed()).await;
        assert!(changed.is_ok(), "links not as expected in time: {links:?}");
    }
}

/// Exactly one link, to `peer`, in `direction`.
fn only(peer: &'static str, direction: Direction) -> impl Fn(&[PeerLink]) -> bool {
    move |links| {
        links.len() == 1 && links[0].peer.machine_guid == peer && links[0].direction == direction
    }
}

async fn client(manager: &Manager, peer: &str) -> LabClient {
    let channel = manager.channel(peer, Duration::from_secs(1)).await.unwrap();
    pb::lab_client::LabClient::new(channel)
}

/// One call each way; each handler sees the other node and the direction.
async fn calls_work_both_ways(dialler: (&Manager, &str), acceptor: (&Manager, &str)) {
    let reply = echo(&mut client(dialler.0, acceptor.1).await, b"up")
        .await
        .unwrap();
    let caller = reply.caller.unwrap();
    assert_eq!(caller.machine_guid, dialler.1);
    assert_eq!(caller.direction, pb::caller::Direction::Child as i32);

    let reply = echo(&mut client(acceptor.0, dialler.1).await, b"down")
        .await
        .unwrap();
    let caller = reply.caller.unwrap();
    assert_eq!(caller.machine_guid, acceptor.1);
    assert_eq!(caller.direction, pb::caller::Direction::Parent as i32);
}

/// Waits until no task is left on the runtime.
async fn no_task_left(within: Duration) {
    let metrics = tokio::runtime::Handle::current().metrics();
    let deadline = Instant::now() + within;

    while metrics.num_alive_tasks() > 0 {
        assert!(
            Instant::now() < deadline,
            "{} tasks are left",
            metrics.num_alive_tasks()
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

// Test 29.
#[tokio::test]
async fn dialled_link_comes_up_and_calls_work_both_ways() {
    let parent_manager = manager(PARENT_GUID, quick());
    let child_manager = manager(CHILD_GUID, quick());
    let listener = Listener::start(&parent_manager).await;

    let _target = follow(
        &child_manager,
        Some(target(listener.addr, Some(PARENT_GUID))),
    );
    let within = Duration::from_secs(2);
    let links = until(
        &child_manager,
        within,
        only(PARENT_GUID, Direction::Dialled),
    )
    .await;
    assert_eq!(links[0].peer, peer(PARENT_GUID));
    let links = until(
        &parent_manager,
        within,
        only(CHILD_GUID, Direction::Accepted),
    )
    .await;
    assert_eq!(links[0].peer, peer(CHILD_GUID));

    calls_work_both_ways((&child_manager, CHILD_GUID), (&parent_manager, PARENT_GUID)).await;
    listener.stop().await;
}

// Test 30. The acceptor goes away; while it is away a stand-in on the same
// port logs when each dial arrives and closes it. Then the acceptor starts
// again on that port.
#[tokio::test]
async fn redial_after_the_far_end_restarts() {
    let config = ManagerConfig {
        redial_min: Duration::from_millis(40),
        redial_max: Duration::from_millis(400),
        ..ManagerConfig::default()
    };
    let parent_manager = manager(PARENT_GUID, config.clone());
    let child_manager = manager(CHILD_GUID, config.clone());
    let listener = Listener::start(&parent_manager).await;
    let addr = listener.addr;

    let _target = follow(&child_manager, Some(target(addr, Some(PARENT_GUID))));
    let within = Duration::from_secs(2);
    until(
        &child_manager,
        within,
        only(PARENT_GUID, Direction::Dialled),
    )
    .await;

    listener.stop().await;
    let stand_in = tokio::net::TcpListener::bind(addr).await.unwrap();
    parent_manager.shutdown();
    drop(parent_manager);

    let mut arrivals = Vec::new();

    for _ in 0..4 {
        let next = tokio::time::timeout(Duration::from_secs(2), stand_in.accept());
        let (tcp, _) = next.await.expect("no redial arrived").unwrap();
        arrivals.push(Instant::now());
        drop(tcp);
    }
    // Nominal delays 80, 160 and 320 ms, each up to a quarter shorter.
    let gaps: Vec<Duration> = arrivals.windows(2).map(|w| w[1] - w[0]).collect();
    for pair in gaps.windows(2) {
        assert!(pair[1] > pair[0], "the delays do not grow: {gaps:?}");
    }
    assert!(gaps[0] >= Duration::from_millis(60), "{gaps:?}");
    drop(stand_in);

    let restarted = Instant::now();
    let parent_manager = manager(PARENT_GUID, config);
    let listener = Listener::start_on(&parent_manager, addr).await;
    let links = until(&child_manager, within, |links| {
        only(PARENT_GUID, Direction::Dialled)(links) && links[0].since > restarted
    })
    .await;
    // The next delay is the cap, 400 ms, and a dial before the port was
    // bound waits it once more.
    assert!(
        links[0].since - restarted < Duration::from_millis(1200),
        "{:?}",
        links[0].since - restarted
    );

    calls_work_both_ways((&child_manager, CHILD_GUID), (&parent_manager, PARENT_GUID)).await;
    listener.stop().await;
}

// Test 31.
#[tokio::test]
async fn target_change_moves_the_link_and_none_dials_nothing() {
    let first = manager(PARENT_GUID, quick());
    let second = manager(OTHER_GUID, quick());
    let child_manager = manager(CHILD_GUID, quick());
    let first_listener = Listener::start(&first).await;
    let second_listener = Listener::start(&second).await;
    let within = Duration::from_secs(2);

    let targets = follow(
        &child_manager,
        Some(target(first_listener.addr, Some(PARENT_GUID))),
    );
    until(
        &child_manager,
        within,
        only(PARENT_GUID, Direction::Dialled),
    )
    .await;
    until(&first, within, only(CHILD_GUID, Direction::Accepted)).await;
    let old_channel = child_manager
        .channel(PARENT_GUID, Duration::ZERO)
        .await
        .unwrap();

    targets
        .send(Some(target(second_listener.addr, Some(OTHER_GUID))))
        .unwrap();
    until(&child_manager, within, only(OTHER_GUID, Direction::Dialled)).await;
    until(&first, within, |links| links.is_empty()).await;
    until(&second, within, only(CHILD_GUID, Direction::Accepted)).await;

    // A channel is bound to its link.
    let status = echo(&mut pb::lab_client::LabClient::new(old_channel), b"old")
        .await
        .unwrap_err();
    assert!(
        matches!(CallError::from(status), CallError::Unreachable),
        "a call on the replaced link"
    );

    targets.send(None).unwrap();
    until(&child_manager, within, |links| links.is_empty()).await;
    until(&second, within, |links| links.is_empty()).await;

    let (first_seen, second_seen) = (first_listener.arrivals(), second_listener.arrivals());
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(
        first_listener.arrivals(),
        first_seen,
        "dialled the old target"
    );
    assert_eq!(
        second_listener.arrivals(),
        second_seen,
        "dialled after None"
    );
    assert!(child_manager.links().is_empty());

    first_listener.stop().await;
    second_listener.stop().await;
}

/// A dial by hand, as `node` would, with `key`.
pub(super) async fn dial_by_hand(
    addr: SocketAddr,
    node: &LocalNode,
    key: &str,
) -> Result<Link, DialError> {
    let tcp = tokio::net::TcpStream::connect(addr).await.unwrap();
    let services = LabService::new().services();

    dial(
        tcp,
        DialTls::Off,
        node,
        &ApiKey::new(key),
        services,
        &LinkConfig::default(),
    )
    .await
}

// Test 32. Also: a node that fails the key check learns nothing about the
// link that is up.
#[tokio::test]
async fn second_link_from_the_same_peer_is_busy_until_the_first_closes() {
    let parent_manager = manager(PARENT_GUID, quick());
    let child_manager = manager(CHILD_GUID, quick());
    let mut listener = Listener::start(&parent_manager).await;
    let within = Duration::from_secs(2);

    let targets = follow(
        &child_manager,
        Some(target(listener.addr, Some(PARENT_GUID))),
    );
    until(
        &parent_manager,
        within,
        only(CHILD_GUID, Direction::Accepted),
    )
    .await;
    assert_eq!(listener.next().await.unwrap().machine_guid, CHILD_GUID);

    let second = dial_by_hand(listener.addr, &node(CHILD_GUID), KEY).await;
    assert!(matches!(second, Err(DialError::Busy)), "{second:?}");
    let result = listener.next().await;
    assert!(
        matches!(result, Err(AdoptError::Setup(AcceptError::Busy(_)))),
        "{result:?}"
    );

    let wrong_key = dial_by_hand(listener.addr, &node(CHILD_GUID), "wrong key").await;
    assert!(
        matches!(wrong_key, Err(DialError::NotAdmitted)),
        "{wrong_key:?}"
    );
    let result = listener.next().await;
    assert!(
        matches!(result, Err(AdoptError::Setup(AcceptError::NotAdmitted(_)))),
        "{result:?}"
    );

    targets.send(None).unwrap();
    until(&parent_manager, within, |links| links.is_empty()).await;

    let second = dial_by_hand(listener.addr, &node(CHILD_GUID), KEY).await;
    let second = second.expect("the second link is refused after the first closed");
    assert_eq!(second.peer().machine_guid, PARENT_GUID);
    assert_eq!(listener.next().await.unwrap().machine_guid, CHILD_GUID);
    until(
        &parent_manager,
        within,
        only(CHILD_GUID, Direction::Accepted),
    )
    .await;

    listener.stop().await;
}

/// A listener that relays each connection to `to` through its own pair of
/// relay tasks; `flags[n]` stops connection `n` from forwarding.
struct RelayListener {
    addr: SocketAddr,
    flags: Arc<std::sync::Mutex<Vec<Arc<AtomicBool>>>>,
    task: tokio::task::JoinHandle<()>,
}

impl RelayListener {
    async fn start(to: SocketAddr) -> RelayListener {
        let socket = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = socket.local_addr().unwrap();
        let flags = Arc::new(std::sync::Mutex::new(Vec::new()));

        let added = flags.clone();
        let task = tokio::spawn(async move {
            let mut relays = tokio::task::JoinSet::new();

            loop {
                let (near, _) = socket.accept().await.unwrap();
                let far = tokio::net::TcpStream::connect(to).await.unwrap();
                let forward = Arc::new(AtomicBool::new(true));
                added.lock().unwrap().push(forward.clone());

                let (near_read, near_write) = near.into_split();
                let (far_read, far_write) = far.into_split();
                relays.spawn(relay(near_read, far_write, forward.clone()));
                relays.spawn(relay(far_read, near_write, forward));
                while relays.try_join_next().is_some() {}
            }
        });

        RelayListener { addr, flags, task }
    }

    fn connections(&self) -> usize {
        self.flags.lock().unwrap().len()
    }

    fn silence(&self, connection: usize) {
        self.flags.lock().unwrap()[connection].store(false, Ordering::Relaxed);
    }
}

impl Drop for RelayListener {
    fn drop(&mut self) {
        self.task.abort();
    }
}

// Test 33. The child dials through a relay. Once the relay stops forwarding
// the first connection, only the keepalive notices; the parent then admits
// the child's redial, which arrives over a new connection.
#[tokio::test]
async fn silent_first_link_is_closed_and_the_redial_admitted() {
    let config = ManagerConfig {
        link: LinkConfig {
            keepalive_interval: Duration::from_millis(300),
            keepalive_timeout: Duration::from_millis(300),
            ..LinkConfig::default()
        },
        redial_min: Duration::from_millis(50),
        redial_max: Duration::from_millis(400),
        ..ManagerConfig::default()
    };
    let parent_manager = manager(PARENT_GUID, config.clone());
    let child_manager = manager(CHILD_GUID, config);
    let listener = Listener::start(&parent_manager).await;
    let relays = RelayListener::start(listener.addr).await;
    let within = Duration::from_secs(2);

    let _target = follow(&child_manager, Some(target(relays.addr, Some(PARENT_GUID))));
    until(
        &parent_manager,
        within,
        only(CHILD_GUID, Direction::Accepted),
    )
    .await;
    until(
        &child_manager,
        within,
        only(PARENT_GUID, Direction::Dialled),
    )
    .await;

    relays.silence(0);
    let silenced = Instant::now();
    let renewed = |links: &[PeerLink]| links.len() == 1 && links[0].since > silenced;
    let within = Duration::from_secs(5);
    let links = until(&parent_manager, within, renewed).await;
    assert_eq!(links[0].peer.machine_guid, CHILD_GUID);
    until(&child_manager, within, renewed).await;
    assert!(relays.connections() >= 2);

    calls_work_both_ways((&child_manager, CHILD_GUID), (&parent_manager, PARENT_GUID)).await;
    listener.stop().await;
}

/// Two engines, each accepting and each able to dial the other.
struct Twins {
    small: Manager,
    large: Manager,
    small_listener: Listener,
    large_listener: Listener,
}

impl Twins {
    async fn new() -> Twins {
        let (small, large) = (manager(SMALL_GUID, quick()), manager(LARGE_GUID, quick()));
        let small_listener = Listener::start(&small).await;
        let large_listener = Listener::start(&large).await;

        Twins {
            small,
            large,
            small_listener,
            large_listener,
        }
    }

    /// Two links on each end, one per direction, and they stay so: no link
    /// closes, none is added, and each listener saw one dial only. A call
    /// from either goes on the link the other dialled, so its handler sees
    /// the caller as its parent.
    async fn settled_with_two_links(self) {
        let within = Duration::from_secs(3);
        let small = until(&self.small, within, both_ways(LARGE_GUID)).await;
        let large = until(&self.large, within, both_ways(SMALL_GUID)).await;
        let mut changes = (self.small.changes(), self.large.changes());
        changes.0.mark_unchanged();
        changes.1.mark_unchanged();

        // Several redial delays: nothing changes.
        tokio::time::sleep(Duration::from_millis(400)).await;
        assert_eq!(self.small.links(), small);
        assert_eq!(self.large.links(), large);
        assert!(
            !changes.0.has_changed().unwrap(),
            "a link of the smaller changed"
        );
        assert!(
            !changes.1.has_changed().unwrap(),
            "a link of the larger changed"
        );
        let arrivals = (
            self.small_listener.arrivals(),
            self.large_listener.arrivals(),
        );
        assert_eq!(arrivals, (1, 1), "somebody redialled");

        for (from, from_guid, to_guid) in [
            (&self.small, SMALL_GUID, LARGE_GUID),
            (&self.large, LARGE_GUID, SMALL_GUID),
        ] {
            let reply = echo(&mut client(from, to_guid).await, b"x").await.unwrap();
            let caller = reply.caller.unwrap();
            let seen = (caller.machine_guid.as_str(), caller.direction);
            assert_eq!(seen, (from_guid, pb::caller::Direction::Parent as i32));
        }

        self.small_listener.stop().await;
        self.large_listener.stop().await;
    }
}

/// Exactly two links, both with `peer`: the one dialled to it and the one
/// accepted from it.
fn both_ways(peer: &'static str) -> impl Fn(&[PeerLink]) -> bool {
    move |links| {
        let with = |direction| {
            links
                .iter()
                .any(|l| l.peer.machine_guid == peer && l.direction == direction)
        };
        links.len() == 2 && with(Direction::Dialled) && with(Direction::Accepted)
    }
}

/// A relay that holds its first connection until released, so a dial can be
/// in flight while the other side's link comes up. Later connections pass at
/// once.
struct GatedRelay {
    addr: SocketAddr,
    arrived: tokio::sync::oneshot::Receiver<()>,
    release: tokio::sync::oneshot::Sender<()>,
    task: tokio::task::JoinHandle<()>,
}

impl GatedRelay {
    async fn start(to: SocketAddr) -> GatedRelay {
        let socket = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = socket.local_addr().unwrap();
        let (arrived_tx, arrived) = tokio::sync::oneshot::channel();
        let (release, released) = tokio::sync::oneshot::channel();

        let task = tokio::spawn(async move {
            let mut relays = tokio::task::JoinSet::new();
            let mut gate = Some((arrived_tx, released));

            loop {
                let (near, _) = socket.accept().await.unwrap();
                if let Some((arrived_tx, released)) = gate.take() {
                    let _ = arrived_tx.send(());
                    let _ = released.await;
                }

                let far = tokio::net::TcpStream::connect(to).await.unwrap();
                let forward = Arc::new(AtomicBool::new(true));
                let (near_read, near_write) = near.into_split();
                let (far_read, far_write) = far.into_split();
                relays.spawn(relay(near_read, far_write, forward.clone()));
                relays.spawn(relay(far_read, near_write, forward));
            }
        });

        GatedRelay {
            addr,
            arrived,
            release,
            task,
        }
    }

    /// Waits until the first dial is held at the gate.
    async fn held(&mut self) {
        let arrived = tokio::time::timeout(Duration::from_secs(2), &mut self.arrived);
        arrived.await.expect("no dial reached the gate").unwrap();
    }

    fn open(self) -> tokio::task::JoinHandle<()> {
        let _ = self.release.send(());
        self.task
    }
}

// Test 49 (replaces the three tie tests of test 34). One engine's dial is
// held at a gate until the other engine's dial is up in the reverse
// direction; then it is admitted and kept beside it. Run with the gate on
// the smaller and on the larger machine GUID's dial, since the tie rule
// treated the two orders differently.
async fn a_crossed_dial_is_kept(gated: &str) {
    let mut twins = Twins::new().await;
    let within = Duration::from_secs(2);
    let ((first, first_guid), (second, second_guid)) = match gated == SMALL_GUID {
        true => ((&twins.small, SMALL_GUID), (&twins.large, LARGE_GUID)),
        false => ((&twins.large, LARGE_GUID), (&twins.small, SMALL_GUID)),
    };
    let (first_listener, second_listener) = match gated == SMALL_GUID {
        true => (&mut twins.small_listener, &mut twins.large_listener),
        false => (&mut twins.large_listener, &mut twins.small_listener),
    };

    let mut gate = GatedRelay::start(second_listener.addr).await;
    let _first_target = follow(first, Some(target(gate.addr, Some(second_guid))));
    gate.held().await;

    let _second_target = follow(second, Some(target(first_listener.addr, Some(first_guid))));
    until(first, within, only(second_guid, Direction::Accepted)).await;
    until(second, within, only(first_guid, Direction::Dialled)).await;
    assert!(first_listener.next().await.is_ok());

    let relays = gate.open();
    let result = second_listener.next().await;
    assert!(result.is_ok(), "{result:?}");

    twins.settled_with_two_links().await;
    relays.abort();
}

#[tokio::test]
async fn a_crossed_dial_of_the_smaller_is_kept() {
    a_crossed_dial_is_kept(SMALL_GUID).await;
}

#[tokio::test]
async fn a_crossed_dial_of_the_larger_is_kept() {
    a_crossed_dial_is_kept(LARGE_GUID).await;
}

// Test 49: both dial at the same moment, several times over, so the
// arrivals interleave in different orders.
#[tokio::test]
async fn two_managers_that_dial_each_other_keep_two_links() {
    for _ in 0..5 {
        let twins = Twins::new().await;
        let (small_tx, small_rx) = tokio::sync::watch::channel(None);
        let (large_tx, large_rx) = tokio::sync::watch::channel(None);
        twins.small.follow(small_rx);
        twins.large.follow(large_rx);

        let to_large = target(twins.large_listener.addr, Some(LARGE_GUID));
        let to_small = target(twins.small_listener.addr, Some(SMALL_GUID));
        small_tx.send(Some(to_large)).unwrap();
        large_tx.send(Some(to_small)).unwrap();

        twins.settled_with_two_links().await;
    }
}

/// An acceptor that is not a manager, as node `guid`: it accepts every link
/// and hands it over, so the test can close it.
async fn far_acceptors(
    guid: &'static str,
) -> (
    SocketAddr,
    tokio::sync::mpsc::UnboundedReceiver<Link>,
    tokio::task::JoinHandle<()>,
) {
    let socket = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = socket.local_addr().unwrap();
    let (links_tx, links) = tokio::sync::mpsc::unbounded_channel();

    let task = tokio::spawn(async move {
        loop {
            let (tcp, _) = socket.accept().await.unwrap();
            let services = LabService::new().services();
            let accepted = accept(
                tcp,
                CLIENT_IP,
                AcceptTls::None,
                &node(guid),
                &KeyCheck,
                services,
                &LinkConfig::default(),
            )
            .await;
            let _ = links_tx.send(accepted.unwrap());
        }
    });
    (addr, links, task)
}

/// The engine's link in `direction`; there is one.
fn link_in(links: &[PeerLink], direction: Direction) -> PeerLink {
    let mut found = links.iter().filter(|l| l.direction == direction);
    let link = found.next().expect("no link in that direction").clone();
    assert!(found.next().is_none(), "two links in that direction");
    link
}

// Test 53. The expected node's link toward this engine is up first; the
// dial loop dials anyway and keeps its link. When its link closes it redials
// after the backoff, and the accepted link is untouched throughout.
#[tokio::test]
async fn the_dial_loop_keeps_its_own_link_whatever_is_accepted() {
    let config = ManagerConfig {
        redial_min: Duration::from_millis(100),
        redial_max: Duration::from_millis(400),
        ..ManagerConfig::default()
    };
    let child_manager = manager(CHILD_GUID, config);
    let listener = Listener::start(&child_manager).await;
    let (parent_addr, mut parent_links, parent_task) = far_acceptors(PARENT_GUID).await;
    let within = Duration::from_secs(2);

    let accepted = dial_by_hand(listener.addr, &node(PARENT_GUID), KEY)
        .await
        .unwrap();
    let before = until(
        &child_manager,
        within,
        only(PARENT_GUID, Direction::Accepted),
    )
    .await;

    let _target = follow(&child_manager, Some(target(parent_addr, Some(PARENT_GUID))));
    let next = tokio::time::timeout(within, parent_links.recv());
    let first = next
        .await
        .expect("no dial while a link from the node is up");
    let first = first.unwrap();
    let links = until(&child_manager, within, both_ways(PARENT_GUID)).await;
    assert_eq!(link_in(&links, Direction::Accepted), before[0]);

    // Kept: several redial delays later nothing was dialled again.
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(parent_links.try_recv().is_err(), "dialled again");
    assert_eq!(child_manager.links(), links);

    // The dialled link closes: a redial after 75 to 100 ms (the first
    // backoff, a link that lived under 10 s).
    let closed_at = Instant::now();
    first.close();
    let next = tokio::time::timeout(within, parent_links.recv());
    let second = next.await.expect("no redial").unwrap();
    let gap = closed_at.elapsed();
    assert!(
        gap >= Duration::from_millis(75) && gap < Duration::from_millis(600),
        "{gap:?}"
    );

    let links = until(&child_manager, within, |links| {
        both_ways(PARENT_GUID)(links) && link_in(links, Direction::Dialled).since > closed_at
    })
    .await;
    assert_eq!(link_in(&links, Direction::Accepted), before[0]);
    assert!(!accepted.is_closed(), "the accepted link closed");

    drop((first, second, accepted));
    parent_task.abort();
    listener.stop().await;
}

// Test 35.
#[tokio::test]
async fn channel_waits_for_a_link() {
    let parent_manager = manager(PARENT_GUID, quick());
    let child_manager = manager(CHILD_GUID, quick());
    let listener = Listener::start(&parent_manager).await;

    let started = Instant::now();
    let none = child_manager
        .channel(PARENT_GUID, Duration::from_millis(200))
        .await;
    let elapsed = started.elapsed();
    assert!(matches!(none, Err(CallError::Unreachable)), "{none:?}");
    assert!(
        elapsed >= Duration::from_millis(200) && elapsed < Duration::from_secs(1),
        "{elapsed:?}"
    );

    let waiting = {
        let child_manager = child_manager.clone();
        tokio::spawn(async move {
            let channel = child_manager
                .channel(PARENT_GUID, Duration::from_secs(5))
                .await;
            (channel, Instant::now())
        })
    };
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(!waiting.is_finished());

    let _target = follow(
        &child_manager,
        Some(target(listener.addr, Some(PARENT_GUID))),
    );
    let links = until(
        &child_manager,
        Duration::from_secs(2),
        only(PARENT_GUID, Direction::Dialled),
    )
    .await;
    let (channel, returned) = waiting.await.unwrap();
    assert!(returned >= links[0].since, "returned before the link");
    assert!(
        returned - links[0].since < Duration::from_millis(250),
        "{:?} after the link came",
        returned - links[0].since
    );

    let reply = echo(&mut pb::lab_client::LabClient::new(channel.unwrap()), b"x")
        .await
        .unwrap();
    assert_eq!(&reply.payload[..], b"x");
    listener.stop().await;
}

// Test 37. Two diallers connect and send nothing; a third connection is
// closed at once. One silent setup ends because its dialler leaves, the
// other because its accept is cancelled (its future dropped); both slots
// are free again and setups work.
#[tokio::test]
async fn setups_in_flight_are_capped() {
    let config = ManagerConfig {
        max_setups: 2,
        ..quick()
    };
    let parent_manager = manager(PARENT_GUID, config);
    let mut listener = Listener::start(&parent_manager).await;
    let in_flight = |n: usize| {
        let parent_manager = parent_manager.clone();
        async move {
            let deadline = Instant::now() + Duration::from_secs(1);
            while parent_manager.setups_in_flight() != n {
                assert!(Instant::now() < deadline, "setups in flight are not {n}");
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        }
    };

    let first = tokio::net::TcpStream::connect(listener.addr).await.unwrap();
    in_flight(1).await;

    // The second silent setup runs in a task of the test, so it can be
    // cancelled.
    let (near, far) = tcp_pair().await;
    let cancelled = {
        let parent_manager = parent_manager.clone();
        tokio::spawn(async move {
            let _ = parent_manager
                .accept(far, CLIENT_IP, AcceptTls::None, &KeyCheck)
                .await;
        })
    };
    in_flight(2).await;

    let mut third = tokio::net::TcpStream::connect(listener.addr).await.unwrap();
    let mut byte = [0u8; 1];
    let read = tokio::time::timeout(Duration::from_millis(500), third.read(&mut byte)).await;
    match read.expect("the third connection is still open") {
        Ok(0) | Err(_) => {}
        Ok(n) => panic!("read {n} bytes on a connection beyond the cap"),
    }
    let result = listener.next().await;
    assert!(
        matches!(result, Err(AdoptError::TooManySetups(2))),
        "{result:?}"
    );

    drop(first);
    in_flight(1).await;
    let result = listener.next().await;
    assert!(
        matches!(result, Err(AdoptError::Setup(AcceptError::Io(_)))),
        "{result:?}"
    );

    cancelled.abort();
    let _ = cancelled.await;
    in_flight(0).await;
    drop(near);

    let mut links = Vec::new();

    for guid in [CHILD_GUID, OTHER_GUID] {
        let link = dial_by_hand(listener.addr, &node(guid), KEY).await.unwrap();
        assert_eq!(link.peer().machine_guid, PARENT_GUID);
        assert!(listener.next().await.is_ok());
        links.push(link);
    }
    assert_eq!(parent_manager.links().len(), 2);
    listener.stop().await;
}

// Test 38, the manager: a node whose target is its own address is refused at
// every attempt, and its attempts are spaced by the backoff.
#[tokio::test]
async fn node_that_dials_itself_is_refused() {
    let lone = manager(PARENT_GUID, quick());
    let mut listener = Listener::start(&lone).await;

    let _target = follow(&lone, Some(target(listener.addr, None)));
    for _ in 0..2 {
        let result = listener.next().await;
        let Err(AdoptError::Setup(AcceptError::NotAdmitted(refusal))) = &result else {
            panic!("expected not admitted, got {result:?}");
        };
        assert!(refusal.reason().contains("this node"), "{refusal}");
    }

    // 20, 40, 80, 160 ms...: a handful of attempts in 400 ms, not a spin.
    let seen = listener.arrivals();
    tokio::time::sleep(Duration::from_millis(400)).await;
    let attempts = listener.arrivals() - seen;
    assert!(attempts <= 6, "{attempts} attempts in 400 ms");
    assert!(lone.links().is_empty());
    listener.stop().await;
}

/// An acceptor that is not a manager: it accepts one link and hands it over.
async fn far_acceptor() -> (SocketAddr, tokio::task::JoinHandle<Link>) {
    let socket = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = socket.local_addr().unwrap();

    let task = tokio::spawn(async move {
        let (tcp, _) = socket.accept().await.unwrap();
        let services = LabService::new().services();
        let config = LinkConfig::default();
        let parent = node(PARENT_GUID);
        accept(
            tcp,
            CLIENT_IP,
            AcceptTls::None,
            &parent,
            &AdmitAll::default(),
            services,
            &config,
        )
        .await
        .unwrap()
    });
    (addr, task)
}

// Test 39. The child manager holds a link it dialled and a link it accepted;
// the far ends are plain links, so the test sees their `closed()`.
#[tokio::test]
async fn shutdown_closes_every_link_and_leaves_no_task() {
    let child_manager = manager(CHILD_GUID, quick());
    let listener = Listener::start(&child_manager).await;
    let (parent_addr, parent_task) = far_acceptor().await;

    let targets = follow(&child_manager, Some(target(parent_addr, Some(PARENT_GUID))));
    let parent_end = parent_task.await.unwrap();
    let other_end = dial_by_hand(listener.addr, &node(OTHER_GUID), KEY)
        .await
        .unwrap();
    until(&child_manager, Duration::from_secs(2), |links| {
        links.len() == 2
    })
    .await;

    child_manager.shutdown();
    assert!(child_manager.links().is_empty());
    for far_end in [&parent_end, &other_end] {
        let closed = tokio::time::timeout(Duration::from_secs(1), far_end.closed()).await;
        assert_eq!(closed.expect("a far end is still open"), Closed::Peer);
    }

    // The manager's handle is still alive: shutdown alone ended its tasks.
    listener.stop().await;
    drop((parent_end, other_end, targets));
    no_task_left(Duration::from_secs(1)).await;
    drop(child_manager);
}

// Test 39, without shutdown: dropping the last handle does the same.
#[tokio::test]
async fn dropping_the_last_handle_closes_every_link_and_leaves_no_task() {
    let child_manager = manager(CHILD_GUID, quick());
    let (parent_addr, parent_task) = far_acceptor().await;

    let targets = follow(&child_manager, Some(target(parent_addr, Some(PARENT_GUID))));
    let parent_end = parent_task.await.unwrap();
    until(&child_manager, Duration::from_secs(2), |links| {
        links.len() == 1
    })
    .await;

    drop(child_manager);
    let closed = tokio::time::timeout(Duration::from_secs(1), parent_end.closed()).await;
    assert_eq!(closed.expect("the far end is still open"), Closed::Peer);

    drop((parent_end, targets));
    no_task_left(Duration::from_secs(1)).await;
}
