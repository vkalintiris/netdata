//! The manager: the links of one engine. It adopts the links it accepts,
//! keeps one link dialled to a target, and hands out channels by node: to a
//! neighbour, or through the neighbour its router names as the next hop. The
//! serving side of its links asks it which link a passed call goes on.
//!
//! A link belongs to one streaming relation, and its direction is its role.
//! The registry holds at most one dialled link, the one the dial loop made to
//! the current target, whose peer is this engine's parent; and at most one
//! accepted link per machine GUID, from a node that gave that GUID and the
//! stream API key. The two are independent: two engines that dial each other
//! keep two links, one per direction, and no rule chooses between them.
//!
//! The registry's lock is a plain mutex and is never held across an await: a
//! decision that needs an asynchronous step after it is made with a
//! reservation (admission, then the rest of the setup) or with a check after
//! the step (a dial, then the registry).

use std::collections::HashMap;
use std::future::Future;
use std::hash::{BuildHasher, Hasher};
use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, Weak};
use std::time::{Duration, Instant};

use crate::account::Accounts;
use crate::route::Hops;
use crate::serve::Serving;
use crate::{
    AcceptError, AcceptTls, Admission, ApiKey, CallError, Closed, DialError, DialTls, Direction,
    Link, LinkChannel, LinkConfig, LocalNode, NodeBelow, PeerNode, Refusal, Repeat, RequestId,
    Router, Services,
};

/// The wait before the first repeat of a call, and before the first look
/// again for a route; each later wait is twice as long, up to
/// [`SPACING_MAX`].
const SPACING_MIN: Duration = Duration::from_millis(100);
const SPACING_MAX: Duration = Duration::from_secs(1);

/// The most calls [`Manager::each`] keeps in flight at one time.
const EACH_IN_FLIGHT: usize = 128;

/// Times and limits of a manager.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManagerConfig {
    /// Every link the manager dials or accepts.
    pub link: LinkConfig,
    /// The bytes the messages of all the manager's links may hold together,
    /// in each direction: the engine has one account of this size for the
    /// messages it sends and one for those it receives, so that a receive
    /// never waits behind its own sends. Each link may hold
    /// `link.message_part` of each. The sent account can go above this by
    /// one chunk.
    pub message_account: usize,
    /// The TCP connect limit of a dial.
    pub connect_timeout: Duration,
    /// The delay after a failed dial starts here and doubles...
    pub redial_min: Duration,
    /// ... up to here. Each delay is up to a quarter shorter, at random, so
    /// engines that lost the same parent do not redial in step.
    pub redial_max: Duration,
    /// A link that lived this long resets the delay.
    pub redial_reset_after: Duration,
    /// Connections in setup on the accepting side at one time; one beyond
    /// that is closed before anything is read.
    pub max_setups: usize,
}

impl Default for ManagerConfig {
    fn default() -> ManagerConfig {
        ManagerConfig {
            link: LinkConfig::default(),
            message_account: 256 * 1024 * 1024,
            connect_timeout: Duration::from_secs(5),
            redial_min: Duration::from_millis(200),
            redial_max: Duration::from_secs(30),
            redial_reset_after: Duration::from_secs(10),
            max_setups: 256,
        }
    }
}

/// Where to dial, and with what.
#[derive(Clone)]
pub struct DialTarget {
    pub address: SocketAddr,
    pub tls: DialTls,
    pub api_key: ApiKey,
    /// The machine GUID expected there, when known. A dial that reaches
    /// another node is logged, and its link kept under that node's GUID.
    pub expect: Option<String>,
}

impl std::fmt::Debug for DialTarget {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let tls = matches!(self.tls, DialTls::On { .. });
        f.debug_struct("DialTarget")
            .field("address", &self.address)
            .field("tls", &tls)
            .field("api_key", &self.api_key)
            .field("expect", &self.expect)
            .finish()
    }
}

/// One link the manager holds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PeerLink {
    pub peer: PeerNode,
    pub direction: Direction,
    /// When the manager adopted the link.
    pub since: Instant,
}

/// Why [`Manager::accept`] did not adopt a link.
#[derive(Debug, thiserror::Error)]
pub enum AdoptError {
    #[error("{0} setups are already in flight; the connection was closed")]
    TooManySetups(usize),
    #[error("the manager is shut down")]
    ShutDown,
    #[error(transparent)]
    Setup(#[from] AcceptError),
}

/// The links of one engine. Clones share the manager; dropping the last one
/// closes every link and stops dialling, as [`Manager::shutdown`] does.
///
/// A handler finds a copy of the manager of its link in the request's
/// extensions (`request.extensions().get::<Manager>()`). That copy, and its
/// clones, do not own the links: they never keep them up. Once the engine
/// drops its last own copy, or shuts the manager down, the links close and
/// [`Manager::channel`], [`Manager::call`] and [`Manager::each`] answer
/// [`CallError::Unreachable`] at once on every copy.
#[derive(Clone)]
pub struct Manager {
    inner: Inner,
}

#[derive(Clone)]
enum Inner {
    // A copy of the engine: the last one dropped shuts the manager down.
    Own(Arc<Handle>),
    // The copy in a request. Never turned into an owner; weak, so a copy a
    // handler keeps holds nothing of the manager while it is not calling.
    Request(Weak<Shared>),
}

// Tasks of the manager hold `Shared`, never `Handle`, and requests hold a
// weak `Shared`, so the engine's last own copy is what ends them.
struct Handle {
    shared: Arc<Shared>,
}

impl Drop for Handle {
    fn drop(&mut self) {
        self.shared.shutdown();
    }
}

impl std::fmt::Debug for Manager {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let own = matches!(self.inner, Inner::Own(_));
        let local = self.shared().map(|shared| shared.local.clone());

        f.debug_struct("Manager")
            .field("local", &local)
            .field("own", &own)
            .finish_non_exhaustive()
    }
}

impl Manager {
    /// A manager for `local`, offering `services` to every far engine. `router`
    /// names the next hop toward a node below this one; [`crate::NoRoutes`]
    /// knows none.
    ///
    /// # Panics
    ///
    /// When the part of one link is larger than the accounts of the engine:
    /// a message that fits the part could then never fit an account.
    pub fn new(
        local: LocalNode,
        services: Services,
        router: Arc<dyn Router>,
        config: ManagerConfig,
    ) -> Manager {
        assert!(
            config.link.message_part <= config.message_account,
            "the part of a link ({} bytes) is larger than the accounts of the engine ({} bytes)",
            config.link.message_part,
            config.message_account
        );
        let (changes, _) = tokio::sync::watch::channel(0);
        let accounts = Accounts::new(config.message_account);
        let setups = Arc::new(tokio::sync::Semaphore::new(config.max_setups));
        let local_key = local.machine_guid.to_ascii_lowercase();

        let shared = Shared {
            local,
            local_key,
            services,
            router,
            config,
            accounts,
            state: Mutex::new(State::default()),
            changes,
            setups,
            stop: tokio_util::sync::CancellationToken::new(),
            following: AtomicBool::new(false),
        };
        Manager {
            inner: Inner::Own(Arc::new(Handle {
                shared: Arc::new(shared),
            })),
        }
    }

    /// The accounts of the engine's messages; `None` once a request's copy
    /// outlived the manager.
    #[cfg(all(test, feature = "lab"))]
    pub(crate) fn accounts(&self) -> Option<Accounts> {
        Some(self.shared()?.accounts.clone())
    }

    /// What the manager shares; `None` once a request's copy outlived it.
    fn shared(&self) -> Option<Arc<Shared>> {
        match &self.inner {
            Inner::Own(handle) => Some(handle.shared.clone()),
            Inner::Request(shared) => shared.upgrade(),
        }
    }

    /// Runs the setup on a connection the agent handed over and adopts the
    /// link. `admission` (the key check) runs first; only a node it admits
    /// can learn, as a busy answer, that a link with it exists.
    pub async fn accept<A: Admission>(
        &self,
        tcp: tokio::net::TcpStream,
        client_ip: &str,
        tls: AcceptTls,
        admission: &A,
    ) -> Result<PeerNode, AdoptError> {
        let Some(shared) = self.shared() else {
            return Err(AdoptError::ShutDown);
        };
        let shared = &shared;
        if shared.stop.is_cancelled() {
            return Err(AdoptError::ShutDown);
        }

        // Held until the setup and the lanes are done, whichever way.
        let Ok(_permit) = shared.setups.clone().try_acquire_owned() else {
            drop(tcp);
            tracing::debug!(
                client_ip,
                "link connection closed: too many setups in flight"
            );
            return Err(AdoptError::TooManySetups(shared.config.max_setups));
        };

        let gate = Gate {
            shared,
            caller: admission,
            reservation: Mutex::new(None),
        };
        let link = crate::link::accept_with(
            tcp,
            client_ip,
            tls,
            &shared.local,
            &gate,
            shared.serving(),
            &shared.config.link,
        )
        .await?;

        let reservation = gate
            .reservation
            .into_inner()
            .unwrap_or_else(|e| e.into_inner())
            .expect("an accepted link passed the gate, which reserved its peer");
        let peer = link.peer().clone();

        shared.adopt(link, Some(reservation))?;
        Ok(peer)
    }

    /// Keeps a link dialled to the target, for as long as the manager lives.
    /// Called once; a further call is ignored.
    pub fn follow(&self, target: tokio::sync::watch::Receiver<Option<DialTarget>>) {
        let Some(shared) = self.shared() else {
            return;
        };
        if shared.following.swap(true, Ordering::SeqCst) {
            tracing::warn!("the link manager already follows a target; the new one is ignored");
            return;
        }
        if shared.stop.is_cancelled() {
            return;
        }

        let dialler = DialLoop {
            backoff: Backoff::new(shared.config.redial_min, shared.config.redial_max),
            shared: shared.clone(),
            targets: target,
            targets_open: true,
            target: None,
            ours: None,
            retry_at: None,
            streak: None,
        };
        tokio::spawn(dialler.run());
    }

    /// A channel whose calls reach the node `machine_guid`, on the first of
    /// these that is held:
    ///
    /// 1. the link the node dialled to this engine (this engine is its parent
    ///    there);
    /// 2. the link the router's next hop dialled to this engine, which passes
    ///    the calls on (a routed call goes down, so never the dialled link);
    /// 3. the link this engine dialled, when its peer is the node.
    ///
    /// It waits up to `wait` for one, looking again whenever a link comes or
    /// goes and once more at the end; `CallError::Unreachable` otherwise, and
    /// at once when the manager is shut down. Every call names the node in
    /// the metadata key [`crate::TARGET_KEY`].
    ///
    /// The channel is bound to the link held now: once that link is replaced
    /// or lost its calls are `Unreachable`, and the caller asks again.
    pub async fn channel(
        &self,
        machine_guid: &str,
        wait: Duration,
    ) -> Result<LinkChannel, CallError> {
        let Some(shared) = self.shared() else {
            return Err(CallError::Unreachable);
        };
        let key = machine_guid.to_ascii_lowercase();
        let deadline = deadline_after(wait);

        shared.wait_toward(&key, deadline, Looks::AtTheEnd).await
    }

    /// One call to the node `machine_guid`, within `within`. `attempt` makes
    /// a generated client from the channel it is given and calls it; the
    /// manager may run it more than once:
    ///
    /// 1. one deadline (now plus `within`) and one request id for every
    ///    attempt;
    /// 2. every attempt takes a channel again (see [`Manager::channel`]), so
    ///    a node that moved is followed; it waits for one as long as the time
    ///    lasts, looking again at the spacing of rule 6 as well, and is
    ///    [`CallError::Unreachable`] when none came;
    /// 3. the channel adds the request id and a `grpc-timeout` of the time
    ///    left to every call that has none of its own;
    /// 4. an attempt still running when the time is used ends with
    ///    [`CallError::DeadlineExceeded`];
    /// 5. `Unreachable` is always tried again, [`CallError::LinkLost`] only
    ///    with [`Repeat::Safe`]; every other outcome is returned;
    /// 6. before another attempt the manager waits 100 ms, then twice as
    ///    long each time, up to 1 s; when the time is used before the next
    ///    attempt can start, the last attempt's outcome is returned;
    /// 7. for a stream, the attempts end when the response starts; bound the
    ///    stream with [`crate::with_deadline`].
    ///
    /// Once the manager is shut down, a call answers `Unreachable` at once;
    /// a call already between attempts returns its last outcome.
    pub async fn call<T, F, Fut>(
        &self,
        machine_guid: &str,
        within: Duration,
        repeat: Repeat,
        mut attempt: F,
    ) -> Result<T, CallError>
    where
        F: FnMut(LinkChannel) -> Fut,
        Fut: Future<Output = Result<T, tonic::Status>>,
    {
        let deadline = deadline_after(within);

        self.call_until(
            machine_guid,
            deadline,
            RequestId::new(),
            repeat,
            &mut attempt,
        )
        .await
    }

    /// The same call to each node of `nodes`, by the rules of
    /// [`Manager::call`], under one deadline (now plus `within`), each with a
    /// request id of its own; `attempt` is given the node and the channel.
    /// At most 128 calls are in flight at one time; a call that is slow
    /// holds one of those places, not the calls behind it. The outcomes are
    /// one per node, in the order of `nodes`, never fewer; a node given
    /// twice is called twice.
    ///
    /// Meant for one call per link, as an engine that asks its direct
    /// children: calls to many nodes behind one hop share the eight call
    /// slots of that link.
    pub async fn each<T, F, Fut>(
        &self,
        nodes: &[String],
        within: Duration,
        repeat: Repeat,
        attempt: F,
    ) -> Vec<Result<T, CallError>>
    where
        F: Fn(&str, LinkChannel) -> Fut,
        Fut: Future<Output = Result<T, tonic::Status>>,
    {
        let deadline = deadline_after(within);
        let attempt = &attempt;

        let mut calls = Vec::with_capacity(nodes.len());
        for (place, node) in nodes.iter().enumerate() {
            let node = node.as_str();
            calls.push(async move {
                let mut one = |channel| attempt(node, channel);
                let outcome = self
                    .call_until(node, deadline, RequestId::new(), repeat, &mut one)
                    .await;
                (place, outcome)
            });
        }

        // In the order they end, so a slow call holds one of the places in
        // flight and not the calls behind it; each outcome then takes the
        // place of its node.
        let mut ended = std::pin::pin!(futures_util::StreamExt::buffer_unordered(
            futures_util::stream::iter(calls),
            EACH_IN_FLIGHT,
        ));
        let mut outcomes = Vec::with_capacity(nodes.len());
        outcomes.resize_with(nodes.len(), || None);
        while let Some((place, outcome)) = futures_util::StreamExt::next(&mut ended).await {
            outcomes[place] = Some(outcome);
        }

        let mut each = Vec::with_capacity(nodes.len());
        for outcome in outcomes {
            each.push(
                outcome
                    .unwrap_or_else(|| unreachable!("every call of `each` ends with an outcome")),
            );
        }
        each
    }

    /// Every node below this one, with its next hop when known, as the
    /// router lists them. Empty once a request's copy outlived the manager.
    pub fn below(&self) -> Vec<NodeBelow> {
        let Some(shared) = self.shared() else {
            return Vec::new();
        };

        let mut below = shared.router.below();
        for node in &mut below {
            node.machine_guid.make_ascii_lowercase();
            if let Some(next_hop) = &mut node.next_hop {
                next_hop.make_ascii_lowercase();
            }
        }
        below
    }

    /// This node, as the manager was made for it; `None` once a request's
    /// copy outlived the manager. Services are built before the node is
    /// known, so a handler learns it here.
    pub fn local(&self) -> Option<LocalNode> {
        let shared = self.shared()?;
        Some(shared.local.clone())
    }

    /// The rules of [`Manager::call`], for one call whose deadline and
    /// request id are given.
    async fn call_until<T, F, Fut>(
        &self,
        machine_guid: &str,
        deadline: tokio::time::Instant,
        id: RequestId,
        repeat: Repeat,
        attempt: &mut F,
    ) -> Result<T, CallError>
    where
        F: FnMut(LinkChannel) -> Fut,
        Fut: Future<Output = Result<T, tonic::Status>>,
    {
        let key = machine_guid.to_ascii_lowercase();
        let mut spacing = SPACING_MIN;

        loop {
            let err = match self.attempt(&key, deadline, id, attempt).await {
                Ok(value) => return Ok(value),
                Err(err) => err,
            };

            let again = match err {
                CallError::Unreachable => true,
                CallError::LinkLost => repeat == Repeat::Safe,
                _ => false,
            };
            if !again {
                return Err(err);
            }

            let Some(shared) = self.shared() else {
                return Err(err);
            };
            let next = tokio::time::Instant::now() + spacing;
            if shared.stop.is_cancelled() || next >= deadline {
                return Err(err);
            }
            tokio::select! {
                _ = shared.stop.cancelled() => return Err(err),
                _ = tokio::time::sleep_until(next) => {}
            }
            spacing = (spacing * 2).min(SPACING_MAX);
        }
    }

    /// One attempt of a call: a channel within the time, then `attempt` on
    /// it, ended at the deadline.
    async fn attempt<T, F, Fut>(
        &self,
        key: &str,
        deadline: tokio::time::Instant,
        id: RequestId,
        attempt: &mut F,
    ) -> Result<T, CallError>
    where
        F: FnMut(LinkChannel) -> Fut,
        Fut: Future<Output = Result<T, tonic::Status>>,
    {
        let Some(shared) = self.shared() else {
            return Err(CallError::Unreachable);
        };
        let channel = shared.wait_toward(key, deadline, Looks::Spaced).await?;
        drop(shared);

        let channel = channel.for_call(id, deadline);
        match tokio::time::timeout_at(deadline, attempt(channel)).await {
            Ok(Ok(value)) => Ok(value),
            Ok(Err(status)) => Err(CallError::from(status)),
            Err(_) => Err(CallError::DeadlineExceeded),
        }
    }

    /// The links held now: the dialled link first, if any, then the accepted
    /// ones. A node appears twice when a link in each direction is held.
    pub fn links(&self) -> Vec<PeerLink> {
        let Some(shared) = self.shared() else {
            return Vec::new();
        };
        let state = shared.lock();
        let mut links = Vec::new();

        let accepted = state
            .accepted
            .values()
            .filter_map(|entry| entry.held.as_ref());
        for held in state.dialled.iter().chain(accepted) {
            links.push(PeerLink {
                peer: held.link.peer().clone(),
                direction: held.link.direction(),
                since: held.since,
            });
        }
        links
    }

    /// Changes whenever a link is adopted or lost. Once a request's copy
    /// outlived the manager, the receiver is closed.
    pub fn changes(&self) -> tokio::sync::watch::Receiver<u64> {
        match self.shared() {
            Some(shared) => shared.changes.subscribe(),
            None => tokio::sync::watch::channel(0).1,
        }
    }

    /// Closes every link and stops dialling, from any copy. Setups still
    /// running are closed when they finish.
    pub fn shutdown(&self) {
        if let Some(shared) = self.shared() {
            shared.shutdown();
        }
    }

    #[cfg(all(test, feature = "lab"))]
    pub(crate) fn setups_in_flight(&self) -> usize {
        let Some(shared) = self.shared() else {
            return 0;
        };
        shared.config.max_setups - shared.setups.available_permits()
    }
}

/// A link the registry holds, with what identifies it there.
#[derive(Clone)]
struct Held {
    guid: String,
    // Tells this link from a later one to the same peer.
    id: u64,
    link: Link,
    since: Instant,
}

/// The link of `held`, unless it closed and its watcher has not removed it
/// yet.
fn open(held: &Held) -> Option<Link> {
    match held.link.is_closed() {
        true => None,
        false => Some(held.link.clone()),
    }
}

#[derive(Default)]
struct State {
    // The link the dial loop made to its current target. Only the dial loop
    // adopts one; the link's watcher, the dial loop and shutdown remove it.
    dialled: Option<Held>,
    // The accepted links and the setups in flight, by the machine GUID the
    // dialler gave.
    accepted: HashMap<String, Entry>,
    next_id: u64,
    shut_down: bool,
}

#[derive(Default)]
struct Entry {
    held: Option<Held>,
    // A setup from this node passed admission and has not ended yet.
    accepting: bool,
}

impl State {
    /// Drops the entry of a dialler that has neither a link nor a setup.
    fn prune(&mut self, guid: &str) {
        if let Some(entry) = self.accepted.get(guid)
            && entry.held.is_none()
            && !entry.accepting
        {
            self.accepted.remove(guid);
        }
    }

    /// The slot of a link in `direction` to or from `guid`.
    fn slot(&mut self, direction: Direction, guid: &str) -> Option<&mut Option<Held>> {
        match direction {
            Direction::Dialled => Some(&mut self.dialled),
            Direction::Accepted => self.accepted.get_mut(guid).map(|entry| &mut entry.held),
        }
    }

    /// Whether `held` is still the link in its slot.
    fn is_current(&mut self, held: &Held) -> bool {
        let slot = self.slot(held.link.direction(), &held.guid);
        slot.is_some_and(|slot| slot.as_ref().is_some_and(|h| h.id == held.id))
    }
}

struct Shared {
    local: LocalNode,
    // The local machine GUID in lower case.
    local_key: String,
    services: Services,
    router: Arc<dyn Router>,
    config: ManagerConfig,
    // What the messages of all the links hold, sent and received.
    accounts: Accounts,
    state: Mutex<State>,
    changes: tokio::sync::watch::Sender<u64>,
    setups: Arc<tokio::sync::Semaphore>,
    // Ends the dial loop.
    stop: tokio_util::sync::CancellationToken,
    following: AtomicBool,
}

impl Hops for Shared {
    fn next_hop(&self, target: &str) -> Option<String> {
        let next = self.router.next_hop(target)?;
        Some(next.to_ascii_lowercase())
    }

    // A passed call goes down, on the link the next hop dialled.
    fn channel(&self, machine_guid: &str) -> Option<LinkChannel> {
        let link = self.accepted_link(machine_guid)?;
        Some(link.channel())
    }
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn bump(&self) {
        self.changes.send_modify(|n| *n = n.wrapping_add(1));
    }

    /// The accepting side's rules, at admission, after the key check passed:
    /// one accepted link per machine GUID, and one setup at a time from it.
    /// A link this engine dialled to the same node does not count.
    fn reserve(self: &Arc<Self>, guid: &str) -> Result<Reservation, Refusal> {
        let mut state = self.lock();
        if state.shut_down {
            return Err(Refusal::busy("the manager is shut down"));
        }

        let entry = state.accepted.entry(guid.to_owned()).or_default();
        if entry.accepting {
            return Err(Refusal::busy("another setup from this node is in flight"));
        }
        if entry.held.is_some() {
            return Err(Refusal::busy("a link from this node is up"));
        }

        entry.accepting = true;
        Ok(Reservation {
            shared: self.clone(),
            guid: guid.to_owned(),
            armed: true,
        })
    }

    /// Takes a link that came up into its slot and starts the task that
    /// removes it when it closes. An accepted link comes with the
    /// reservation of its dialler.
    fn adopt(
        self: &Arc<Self>,
        link: Link,
        reservation: Option<Reservation>,
    ) -> Result<Held, AdoptError> {
        let guid = link.peer().machine_guid.clone();
        let direction = link.direction();

        let adopted = {
            let mut state = self.lock();
            if let Some(mut reservation) = reservation {
                reservation.armed = false;
                if let Some(entry) = state.accepted.get_mut(&guid) {
                    entry.accepting = false;
                }
            }

            if state.shut_down {
                state.prune(&guid);
                drop(state);
                link.close();
                return Err(AdoptError::ShutDown);
            }

            let id = state.next_id;
            state.next_id += 1;

            let held = Held {
                guid: guid.clone(),
                id,
                link,
                since: Instant::now(),
            };
            // Neither slot is taken here: the dial loop dials only once its
            // own link is gone, and the reservation kept every other link
            // from this dialler out. A link in it would be replaced.
            let replaced = match direction {
                Direction::Dialled => state.dialled.replace(held.clone()),
                Direction::Accepted => {
                    let entry = state.accepted.entry(guid.clone()).or_default();
                    entry.held.replace(held.clone())
                }
            };
            self.watch(held.clone());

            (held, replaced)
        };

        let (held, replaced) = adopted;
        if let Some(old) = replaced {
            tracing::debug!(peer = %guid, old = ?old.link.direction(), new = ?direction, "link replaced");
            old.link.close();
        }
        tracing::info!(
            peer = %guid,
            hostname = %held.link.peer().hostname,
            ?direction,
            "link adopted"
        );
        self.bump();
        Ok(held)
    }

    /// The task that waits for an adopted link to close.
    fn watch(self: &Arc<Self>, held: Held) {
        let shared = self.clone();

        tokio::spawn(async move {
            let reason = held.link.closed().await;
            shared.remove(&held, &reason);
        });
    }

    /// Removes a link that closed, if it is still the one in its slot: a
    /// newer link may have taken the slot.
    fn remove(&self, held: &Held, reason: &Closed) {
        let removed = {
            let mut state = self.lock();
            let removed = state.is_current(held);
            if removed && let Some(slot) = state.slot(held.link.direction(), &held.guid) {
                *slot = None;
            }
            state.prune(&held.guid);
            removed
        };

        if removed {
            tracing::info!(peer = %held.guid, %reason, "link lost");
            self.bump();
        }
    }

    /// Closes a link and removes it, if it is still the one held.
    fn discard(&self, held: &Held) {
        held.link.close();
        self.remove(held, &Closed::Local);
    }

    /// The link accepted from `guid`, if it is open. A closed link not yet
    /// removed is no link.
    fn accepted_link(&self, guid: &str) -> Option<Link> {
        let state = self.lock();
        let held = state.accepted.get(guid)?.held.as_ref()?;
        open(held)
    }

    /// The dialled link, if its peer is `guid` and it is open.
    fn dialled_link(&self, guid: &str) -> Option<Link> {
        let state = self.lock();
        let held = state.dialled.as_ref().filter(|held| held.guid == guid)?;
        open(held)
    }

    /// A channel toward `key` (lower case), waiting until `deadline` for
    /// one: it looks again whenever a link comes or goes, and as `looks`
    /// says, since a route can appear without any link changing. Unreachable
    /// when none came, and at once when the manager is shut down.
    async fn wait_toward(
        &self,
        key: &str,
        deadline: tokio::time::Instant,
        looks: Looks,
    ) -> Result<LinkChannel, CallError> {
        let Ok(target) = tonic::codegen::http::HeaderValue::from_str(key) else {
            return Err(CallError::Unreachable);
        };

        // Subscribed before the first look, so no change is missed.
        let mut changes = self.changes.subscribe();
        let mut spacing = SPACING_MIN;

        loop {
            if self.stop.is_cancelled() {
                return Err(CallError::Unreachable);
            }
            if let Some(link) = self.toward(key) {
                return Ok(link.channel_to(target));
            }

            let wake = match looks {
                Looks::AtTheEnd => deadline,
                Looks::Spaced => {
                    let wake = tokio::time::Instant::now() + spacing;
                    spacing = (spacing * 2).min(SPACING_MAX);
                    wake.min(deadline)
                }
            };
            tokio::select! {
                _ = self.stop.cancelled() => return Err(CallError::Unreachable),
                changed = tokio::time::timeout_at(wake, changes.changed()) => match changed {
                    Ok(Ok(())) => {}
                    // The sender lives in `self`; it cannot be gone.
                    Ok(Err(_)) => break,
                    Err(_) if wake < deadline => {}
                    Err(_) => break,
                },
            }
        }

        match looks {
            Looks::AtTheEnd => match self.toward(key) {
                Some(link) => Ok(link.channel_to(target)),
                None => Err(CallError::Unreachable),
            },
            // A channel found at the deadline would leave its attempt no time.
            Looks::Spaced => Err(CallError::Unreachable),
        }
    }

    /// The link a call for `target` goes on; see [`Manager::channel`].
    fn toward(&self, target: &str) -> Option<Link> {
        if let Some(link) = self.accepted_link(target) {
            return Some(link);
        }

        if let Some(next) = Hops::next_hop(self, target)
            && next != self.local_key
            && let Some(link) = self.accepted_link(&next)
        {
            return Some(link);
        }

        self.dialled_link(target)
    }

    /// The serving side of a new link: this manager's services, this
    /// manager for the calls it passes on, a copy of it that does not own
    /// the links for the handlers, and the link's parts of the accounts.
    fn serving(self: &Arc<Self>) -> Serving {
        let hops = Arc::downgrade(self) as Weak<dyn Hops>;
        let manager = Manager {
            inner: Inner::Request(Arc::downgrade(self)),
        };

        Serving::new(
            self.services.clone(),
            &self.local,
            Some(hops),
            Some(manager),
            self.accounts.part(self.config.link.message_part),
        )
    }

    fn shutdown(&self) {
        let mut closing = Vec::new();

        {
            let mut state = self.lock();
            state.shut_down = true;
            if let Some(held) = state.dialled.take() {
                closing.push(held);
            }
            for entry in state.accepted.values_mut() {
                if let Some(held) = entry.held.take() {
                    closing.push(held);
                }
            }
            state.accepted.retain(|_, entry| entry.accepting);
        }
        self.stop.cancel();

        if closing.is_empty() {
            return;
        }
        for held in &closing {
            held.link.close();
        }
        tracing::debug!(links = closing.len(), "link manager shut down");
        self.bump();
    }

    async fn dial(self: &Arc<Self>, target: &DialTarget) -> Result<Link, DialFailure> {
        let connect = tokio::net::TcpStream::connect(target.address);
        let tcp = match tokio::time::timeout(self.config.connect_timeout, connect).await {
            Ok(Ok(tcp)) => tcp,
            Ok(Err(err)) => return Err(DialFailure::Connect(err)),
            Err(_) => return Err(DialFailure::ConnectTimeout(self.config.connect_timeout)),
        };

        let link = crate::link::dial_with(
            tcp,
            target.tls.clone(),
            &self.local,
            &target.api_key,
            self.serving(),
            &self.config.link,
        )
        .await?;
        Ok(link)
    }
}

/// When [`Shared::wait_toward`] looks for a route besides the changes of
/// links.
#[derive(Debug, Clone, Copy)]
enum Looks {
    /// Once more at the deadline, as [`Manager::channel`] does.
    AtTheEnd,
    /// After 100 ms, then twice as long each time up to 1 s, as an attempt
    /// of [`Manager::call`] does, so a route that appears is used while time
    /// is left.
    Spaced,
}

/// Now plus `wait`; a wait too long for the clock is about thirty years.
fn deadline_after(wait: Duration) -> tokio::time::Instant {
    let now = tokio::time::Instant::now();

    match now.checked_add(wait) {
        Some(deadline) => deadline,
        None => now + Duration::from_secs(86_400 * 365 * 30),
    }
}

/// A peer that passed admission, until its link is adopted. Dropping it
/// (the setup failed, timed out or was cancelled) releases the peer.
struct Reservation {
    shared: Arc<Shared>,
    guid: String,
    // Cleared by `adopt`, which releases the peer under its own lock.
    armed: bool,
}

impl Drop for Reservation {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }

        let mut state = self.shared.lock();
        if let Some(entry) = state.accepted.get_mut(&self.guid) {
            entry.accepting = false;
        }
        state.prune(&self.guid);
    }
}

/// The admission a manager runs: the caller's first, then the registry's.
struct Gate<'a, A> {
    shared: &'a Arc<Shared>,
    caller: &'a A,
    reservation: Mutex<Option<Reservation>>,
}

impl<A: Admission> Admission for Gate<'_, A> {
    async fn admit(
        &self,
        machine_guid: &str,
        hostname: &str,
        api_key: &ApiKey,
        client_ip: &str,
    ) -> Result<(), Refusal> {
        self.caller
            .admit(machine_guid, hostname, api_key, client_ip)
            .await?;

        let reservation = self.shared.reserve(machine_guid)?;
        let mut slot = self.reservation.lock().unwrap_or_else(|e| e.into_inner());
        *slot = Some(reservation);
        Ok(())
    }
}

#[derive(Debug, thiserror::Error)]
enum DialFailure {
    #[error("connect failed: {0}")]
    Connect(#[source] std::io::Error),
    #[error("connect not complete within {0:?}")]
    ConnectTimeout(Duration),
    #[error(transparent)]
    Setup(#[from] DialError),
}

/// The reason of a failed dial as the log names it: one class per cause, so
/// a detail that changes between repeats (a port, a time) does not make each
/// failure a new reason.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DialReason {
    CannotConnect,
    Tls,
    NoCommonVersion,
    NotAdmitted,
    Busy,
    Refused,
    Closed,
    SetupTimeout,
    InvalidAnswer,
}

impl DialReason {
    fn text(self) -> &'static str {
        match self {
            DialReason::CannotConnect => "cannot connect",
            DialReason::Tls => "TLS failed",
            DialReason::NoCommonVersion => "no common version",
            DialReason::NotAdmitted => "not admitted",
            DialReason::Busy => "busy",
            DialReason::Refused => "refused",
            DialReason::Closed => "closed before the answer",
            DialReason::SetupTimeout => "setup not complete in time",
            DialReason::InvalidAnswer => "invalid answer",
        }
    }
}

impl DialFailure {
    /// From the type of the error, never from its text. No arm catches the
    /// rest, so a new variant does not compile until it has a reason.
    fn reason(&self) -> DialReason {
        let setup = match self {
            DialFailure::Connect(_) | DialFailure::ConnectTimeout(_) => {
                return DialReason::CannotConnect;
            }
            DialFailure::Setup(setup) => setup,
        };

        match setup {
            DialError::TlsHandshake(_) => DialReason::Tls,
            DialError::NoCommonVersion { .. } => DialReason::NoCommonVersion,
            DialError::NotAdmitted => DialReason::NotAdmitted,
            DialError::Busy => DialReason::Busy,
            DialError::Refused { .. } => DialReason::Refused,
            // An agent refuses a link connection by closing it unread; its
            // access log has the cause, this side does not.
            DialError::Closed => DialReason::Closed,
            DialError::Timeout(_) => DialReason::SetupTimeout,
            DialError::MessageTooLarge { .. }
            | DialError::Undecodable(_)
            | DialError::InvalidAnswer(_)
            | DialError::Lanes(_) => DialReason::InvalidAnswer,
            // The connection failed under the setup for another reason
            // than a close: the network, as for a connect.
            DialError::Io(_) => DialReason::CannotConnect,
        }
    }
}

/// The failed dials toward the current target since the last link to it,
/// or since the target was set.
struct Streak {
    // The reason of the last failure.
    reason: DialReason,
    failures: u64,
    first: Instant,
}

/// The delay between failed dials.
struct Backoff {
    min: Duration,
    max: Duration,
    current: Duration,
}

impl Backoff {
    fn new(min: Duration, max: Duration) -> Backoff {
        Backoff {
            min,
            max,
            current: min,
        }
    }

    /// The next delay, then doubles it up to the maximum.
    fn next(&mut self) -> Duration {
        let delay = self.current;
        self.current = self.current.saturating_mul(2).min(self.max);

        delay.saturating_sub(delay.mul_f64(random_fraction() / 4.0))
    }

    fn reset(&mut self) {
        self.current = self.min;
    }
}

/// A number in [0, 1). Each `RandomState` has new keys, so hashing nothing
/// with it gives a new value; no cryptographic quality is needed.
fn random_fraction() -> f64 {
    let bits = std::collections::hash_map::RandomState::new()
        .build_hasher()
        .finish();

    (bits >> 11) as f64 / (1u64 << 53) as f64
}

/// What interrupted a wait of the dial loop.
enum Wake {
    Stop,
    Target,
}

/// The one loop that follows the target.
struct DialLoop {
    shared: Arc<Shared>,
    targets: tokio::sync::watch::Receiver<Option<DialTarget>>,
    // False once the sender is gone: the last target then stays.
    targets_open: bool,
    target: Option<DialTarget>,
    // The link this loop dialled to the current target.
    ours: Option<Held>,
    backoff: Backoff,
    // No dial before this.
    retry_at: Option<tokio::time::Instant>,
    // None while no dial to the current target failed since its last link.
    streak: Option<Streak>,
}

impl DialLoop {
    async fn run(mut self) {
        self.target = self.targets.borrow_and_update().clone();

        loop {
            match self.step().await {
                Ok(()) => {}
                Err(Wake::Target) => self.retarget(),
                Err(Wake::Stop) => break,
            }
        }
        tracing::debug!("link dial loop stopped");
    }

    /// Waits for `event`, unless the manager stops or the target changes.
    async fn wait<T>(&mut self, event: impl Future<Output = T>) -> Result<T, Wake> {
        tokio::select! {
            _ = self.shared.stop.cancelled() => Err(Wake::Stop),
            _ = target_changed(&mut self.targets, &mut self.targets_open) => Err(Wake::Target),
            out = event => Ok(out),
        }
    }

    /// One wait or one dial. Every path that ends in a dial passed a failure
    /// (which set `retry_at`), the end of a link (likewise, unless the link
    /// lived long) or a change of target, so the loop cannot spin.
    async fn step(&mut self) -> Result<(), Wake> {
        let Some(target) = self.target.clone() else {
            return self.wait(std::future::pending::<()>()).await;
        };

        // Also when its watcher already took it out of the registry: the
        // end of the link is what sets the wait before the next dial.
        if let Some(ours) = self.ours.clone() {
            let reason = self.wait(ours.link.closed()).await?;
            self.link_ended(&ours, &reason);
            return Ok(());
        }

        if let Some(at) = self.retry_at {
            self.wait(tokio::time::sleep_until(at)).await?;
            self.retry_at = None;
            return Ok(());
        }

        let shared = self.shared.clone();
        let result = self.wait(shared.dial(&target)).await?;
        let link = match result {
            Ok(link) => link,
            Err(err) => {
                let delay = self.backoff.next();
                self.dial_failed(target.address, &err, delay);
                self.retry_at = Some(tokio::time::Instant::now() + delay);
                return Ok(());
            }
        };

        let reached = link.peer().machine_guid.clone();
        if let Some(expect) = &target.expect
            && !expect.eq_ignore_ascii_case(&reached)
        {
            tracing::info!(
                address = %target.address,
                expected = %expect,
                peer = %reached,
                "the dial reached another node; its link is kept under its own machine GUID"
            );
        }

        match self.shared.adopt(link, None) {
            Ok(held) => {
                self.ours = Some(held);
                if let Some(streak) = self.streak.take() {
                    let failing = Duration::from_millis(streak.first.elapsed().as_millis() as u64);
                    tracing::info!(
                        address = %target.address,
                        failed_dials = streak.failures,
                        since_first_failure = ?failing,
                        "link up after failed dials"
                    );
                }
            }
            Err(err) => {
                // Only a manager that shuts down refuses; the stop is near.
                // Not a failed dial, so the streak stays as it is.
                let delay = self.backoff.next();
                tracing::debug!(address = %target.address, "dialled link not kept: {err}");
                self.retry_at = Some(tokio::time::Instant::now() + delay);
            }
        }
        Ok(())
    }

    /// Logs a failed dial: at warning when it starts a streak or its reason
    /// differs from the one before, at debug when it repeats that reason.
    fn dial_failed(&mut self, address: SocketAddr, err: &DialFailure, delay: Duration) {
        let reason = err.reason();

        let warn = match &mut self.streak {
            Some(streak) => {
                streak.failures += 1;
                let changed = streak.reason != reason;
                streak.reason = reason;
                changed
            }
            None => {
                self.streak = Some(Streak {
                    reason,
                    failures: 1,
                    first: Instant::now(),
                });
                true
            }
        };

        match warn {
            true => tracing::warn!(
                %address,
                reason = reason.text(),
                error = %err,
                "link dial failed"
            ),
            false => tracing::debug!(
                %address,
                reason = reason.text(),
                error = %err,
                ?delay,
                "link dial failed"
            ),
        }
    }

    fn link_ended(&mut self, ended: &Held, reason: &Closed) {
        // The task that watches the link may not have run yet.
        self.shared.remove(ended, reason);
        self.ours = None;

        if ended.since.elapsed() >= self.shared.config.redial_reset_after {
            self.backoff.reset();
            self.retry_at = None;
        } else {
            let delay = self.backoff.next();
            self.retry_at = Some(tokio::time::Instant::now() + delay);
        }
    }

    /// A new target: the link dialled to the old one is closed and the new
    /// one is dialled at once.
    fn retarget(&mut self) {
        self.target = self.targets.borrow_and_update().clone();
        if let Some(ours) = self.ours.take() {
            self.shared.discard(&ours);
        }

        self.backoff.reset();
        self.retry_at = None;
        self.streak = None;
        tracing::debug!(target = ?self.target, "link target changed");
    }
}

/// Resolves when the target changes; never once its sender is gone.
async fn target_changed(
    targets: &mut tokio::sync::watch::Receiver<Option<DialTarget>>,
    open: &mut bool,
) {
    if *open && targets.changed().await.is_ok() {
        return;
    }

    *open = false;
    std::future::pending::<()>().await
}

#[cfg(test)]
mod tests {
    use super::*;

    const SMALL: &str = "00000000-0000-4000-8000-00000000000a";
    const LARGE: &str = "00000000-0000-4000-8000-00000000000b";

    fn manager(machine_guid: &str) -> Manager {
        let local = LocalNode {
            machine_guid: machine_guid.into(),
            hostname: "host".into(),
        };
        Manager::new(
            local,
            Services::new(),
            Arc::new(crate::NoRoutes),
            ManagerConfig::default(),
        )
    }

    // A setup that passed admission and then failed or was cancelled drops
    // its gate, and with it the reservation.
    #[test]
    fn reservation_is_released_when_dropped() {
        let manager = manager(SMALL);
        let shared = manager.shared().unwrap();

        let first = shared.reserve(LARGE).unwrap();
        let busy = shared.reserve(LARGE).map(|_| ()).unwrap_err();
        assert_eq!(busy.kind(), crate::RefusalKind::Busy);
        drop(first);

        let gate = Gate {
            shared: &shared,
            caller: &(),
            reservation: Mutex::new(Some(shared.reserve(LARGE).unwrap())),
        };
        assert!(shared.reserve(LARGE).is_err());
        drop(gate);

        let again = shared.reserve(LARGE).unwrap();
        drop(again);
        assert!(shared.lock().accepted.is_empty());
    }

    #[test]
    fn backoff_doubles_up_to_the_cap_with_jitter_and_resets() {
        let (min, max) = (Duration::from_millis(100), Duration::from_millis(800));
        let mut backoff = Backoff::new(min, max);

        for round in 0..2 {
            for nominal in [100, 200, 400, 800, 800] {
                let nominal = Duration::from_millis(nominal);
                let delay = backoff.next();
                assert!(
                    delay <= nominal && delay >= nominal.mul_f64(0.75),
                    "round {round}: {delay:?} for {nominal:?}"
                );
            }
            backoff.reset();
        }
    }
}
