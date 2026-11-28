//! The manager: the links of one engine. It adopts the links it accepts,
//! keeps one link dialled to a target, and hands out channels by node: to a
//! neighbour, or through the neighbour its router names as the next hop. The
//! serving side of its links asks it which link a passed call goes on.
//!
//! The registry holds at most one link per peer, keyed by the peer's machine
//! GUID. Its lock is a plain mutex and is never held across an await: a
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

use crate::route::Hops;
use crate::serve::Serving;
use crate::{
    AcceptError, AcceptTls, Admission, ApiKey, CallError, Closed, DialError, DialTls, Direction,
    Link, LinkChannel, LinkConfig, LocalNode, PeerNode, Refusal, Router,
};

/// Times and limits of a manager.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManagerConfig {
    /// Every link the manager dials or accepts.
    pub link: LinkConfig,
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
    /// The machine GUID expected there, when known. While a link to it
    /// exists, in either direction, nothing is dialled.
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
    /// The link came up, but another link to the same node was kept by the
    /// tie rule; the new one was closed.
    #[error("another link to this node is kept; the new link was closed")]
    Duplicate,
    #[error(transparent)]
    Setup(#[from] AcceptError),
}

/// The links of one engine. Clones share the manager; dropping the last one
/// closes every link and stops dialling, as [`Manager::shutdown`] does.
#[derive(Clone)]
pub struct Manager {
    handle: Arc<Handle>,
}

// Tasks of the manager hold `Shared`, never `Handle`, so the last handle of
// the caller is what ends them.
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
        f.debug_struct("Manager")
            .field("local", &self.handle.shared.local)
            .finish_non_exhaustive()
    }
}

impl Manager {
    /// A manager for `local`, offering `routes` to every far engine. `router`
    /// names the next hop toward a node below this one; [`crate::NoRoutes`]
    /// knows none.
    pub fn new(
        local: LocalNode,
        routes: tonic::service::Routes,
        router: Arc<dyn Router>,
        config: ManagerConfig,
    ) -> Manager {
        let (changes, _) = tokio::sync::watch::channel(0);
        let setups = Arc::new(tokio::sync::Semaphore::new(config.max_setups));
        let local_key = local.machine_guid.to_ascii_lowercase();

        let shared = Shared {
            local,
            local_key,
            routes,
            router,
            config,
            state: Mutex::new(State::default()),
            changes,
            setups,
            stop: tokio_util::sync::CancellationToken::new(),
            following: AtomicBool::new(false),
        };
        Manager {
            handle: Arc::new(Handle {
                shared: Arc::new(shared),
            }),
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
        let shared = &self.handle.shared;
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
        let shared = &self.handle.shared;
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
            learned: None,
            retry_at: None,
        };
        tokio::spawn(dialler.run());
    }

    /// A channel whose calls reach the node `machine_guid`: on the link to it
    /// when one is held, otherwise on the link to the next hop the router
    /// names, which passes them on. It waits up to `wait` for either;
    /// `CallError::Unreachable` otherwise. Every call names the node in the
    /// metadata key [`crate::TARGET_KEY`].
    ///
    /// The channel is bound to the link held now: once that link is replaced
    /// or lost its calls are `Unreachable`, and the caller asks again.
    pub async fn channel(
        &self,
        machine_guid: &str,
        wait: Duration,
    ) -> Result<LinkChannel, CallError> {
        let shared = &self.handle.shared;
        let key = machine_guid.to_ascii_lowercase();
        let Ok(target) = tonic::codegen::http::HeaderValue::from_str(&key) else {
            return Err(CallError::Unreachable);
        };
        let deadline = tokio::time::Instant::now() + wait;

        // Subscribed before the first look, so no change is missed.
        let mut changes = shared.changes.subscribe();

        loop {
            if let Some(link) = shared.toward(&key) {
                return Ok(link.channel_to(target));
            }
            match tokio::time::timeout_at(deadline, changes.changed()).await {
                Ok(Ok(())) => {}
                Ok(Err(_)) | Err(_) => break,
            }
        }

        // A route can appear without any link changing: one last look.
        match shared.toward(&key) {
            Some(link) => Ok(link.channel_to(target)),
            None => Err(CallError::Unreachable),
        }
    }

    /// The links held now.
    pub fn links(&self) -> Vec<PeerLink> {
        let state = self.handle.shared.lock();
        let mut links = Vec::new();

        for entry in state.peers.values() {
            if let Some(held) = &entry.held {
                links.push(PeerLink {
                    peer: held.link.peer().clone(),
                    direction: held.link.direction(),
                    since: held.since,
                });
            }
        }
        links
    }

    /// Changes whenever a link is adopted or lost.
    pub fn changes(&self) -> tokio::sync::watch::Receiver<u64> {
        self.handle.shared.changes.subscribe()
    }

    /// Closes every link and stops dialling. Setups still running are closed
    /// when they finish.
    pub fn shutdown(&self) {
        self.handle.shared.shutdown();
    }

    #[cfg(all(test, feature = "lab"))]
    pub(crate) fn setups_in_flight(&self) -> usize {
        let shared = &self.handle.shared;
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

#[derive(Default)]
struct State {
    peers: HashMap<String, Entry>,
    next_id: u64,
    shut_down: bool,
}

#[derive(Default)]
struct Entry {
    held: Option<Held>,
    // A setup from this peer passed admission and has not ended yet.
    accepting: bool,
}

impl State {
    /// Drops the entry of a peer that has neither a link nor a setup.
    fn prune(&mut self, guid: &str) {
        if let Some(entry) = self.peers.get(guid)
            && entry.held.is_none()
            && !entry.accepting
        {
            self.peers.remove(guid);
        }
    }
}

struct Shared {
    local: LocalNode,
    // The local machine GUID in lower case, for the tie rule.
    local_key: String,
    routes: tonic::service::Routes,
    router: Arc<dyn Router>,
    config: ManagerConfig,
    state: Mutex<State>,
    changes: tokio::sync::watch::Sender<u64>,
    setups: Arc<tokio::sync::Semaphore>,
    // Ends the dial loop.
    stop: tokio_util::sync::CancellationToken,
    following: AtomicBool,
}

/// What to do with a new link to a peer, given the one held.
#[derive(Debug, PartialEq, Eq)]
enum Decision {
    /// Keep the new link; close the held one, if any.
    Keep,
    /// Close the new link; the held one stays.
    Refuse,
}

impl Hops for Shared {
    fn next_hop(&self, target: &str) -> Option<String> {
        let next = self.router.next_hop(target)?;
        Some(next.to_ascii_lowercase())
    }

    fn channel(&self, machine_guid: &str) -> Option<LinkChannel> {
        let link = self.open_link(machine_guid)?;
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

    /// One link per peer. Two links dialled by the same side: the newer wins
    /// (the target moved to another address of the same node). Two links
    /// dialled by different sides: the one dialled by the smaller machine
    /// GUID wins, on both ends alike.
    fn decide(&self, peer_key: &str, held: Option<Direction>, new: Direction) -> Decision {
        let Some(held) = held else {
            return Decision::Keep;
        };
        if held == new {
            return match new {
                Direction::Dialled => Decision::Keep,
                // Admission's reservation keeps a second accepted link out.
                Direction::Accepted => Decision::Refuse,
            };
        }

        let winner = match self.local_key.as_str() < peer_key {
            true => Direction::Dialled,
            false => Direction::Accepted,
        };
        match new == winner {
            true => Decision::Keep,
            false => Decision::Refuse,
        }
    }

    /// The accepting side's rules, at admission, after the key check passed.
    fn reserve(self: &Arc<Self>, guid: &str) -> Result<Reservation, Refusal> {
        let mut state = self.lock();
        if state.shut_down {
            return Err(Refusal::busy("the manager is shut down"));
        }

        let entry = state.peers.entry(guid.to_owned()).or_default();
        if entry.accepting {
            return Err(Refusal::busy("another setup with this node is in flight"));
        }
        let held = entry.held.as_ref().map(|h| h.link.direction());
        if self.decide(guid, held, Direction::Accepted) == Decision::Refuse {
            state.prune(guid);
            return Err(Refusal::busy("a link with this node is up"));
        }

        entry.accepting = true;
        Ok(Reservation {
            shared: self.clone(),
            guid: guid.to_owned(),
            armed: true,
        })
    }

    /// Takes a link that came up into the registry, by the same rules, and
    /// starts the task that removes it when it closes.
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
                if let Some(entry) = state.peers.get_mut(&guid) {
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

            let entry = state.peers.entry(guid.clone()).or_default();
            let held = entry.held.as_ref().map(|h| h.link.direction());
            if self.decide(&guid, held, direction) == Decision::Refuse {
                drop(state);
                tracing::debug!(peer = %guid, ?direction, "link closed: another link to this node is kept");
                link.close();
                return Err(AdoptError::Duplicate);
            }

            let held = Held {
                guid: guid.clone(),
                id,
                link,
                since: Instant::now(),
            };
            let replaced = entry.held.replace(held.clone());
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

    /// Removes a link that closed, if it is still the one held: a newer link
    /// to the same peer may have replaced it.
    fn remove(&self, held: &Held, reason: &Closed) {
        let removed = {
            let mut state = self.lock();
            let current = state
                .peers
                .get_mut(&held.guid)
                .filter(|entry| entry.held.as_ref().is_some_and(|h| h.id == held.id));
            let removed = match current {
                Some(entry) => entry.held.take().is_some(),
                None => false,
            };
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

    fn held(&self, guid: &str) -> Option<Held> {
        let state = self.lock();
        state.peers.get(guid).and_then(|entry| entry.held.clone())
    }

    /// The link held now to `guid`, if it is open. A closed link not yet
    /// removed is no link.
    fn open_link(&self, guid: &str) -> Option<Link> {
        let held = self.held(guid)?;
        match held.link.is_closed() {
            true => None,
            false => Some(held.link),
        }
    }

    /// The link a call for `target` goes on: the link to it, or the link to
    /// the router's next hop.
    fn toward(&self, target: &str) -> Option<Link> {
        if let Some(link) = self.open_link(target) {
            return Some(link);
        }

        let next = Hops::next_hop(self, target)?;
        if next == self.local_key {
            return None;
        }
        self.open_link(&next)
    }

    /// The serving side of a new link: this manager's routes, and this
    /// manager for the calls it passes on.
    fn serving(self: &Arc<Self>) -> Serving {
        let hops = Arc::downgrade(self) as Weak<dyn Hops>;
        Serving::new(self.routes.clone(), &self.local, Some(hops))
    }

    fn is_held(&self, held: &Held) -> bool {
        let state = self.lock();
        let entry = state.peers.get(&held.guid);
        entry.is_some_and(|e| e.held.as_ref().is_some_and(|h| h.id == held.id))
    }

    fn shutdown(&self) {
        let mut closing = Vec::new();

        {
            let mut state = self.lock();
            state.shut_down = true;
            for entry in state.peers.values_mut() {
                if let Some(held) = entry.held.take() {
                    closing.push(held);
                }
            }
            state.peers.retain(|_, entry| entry.accepting);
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
        if let Some(entry) = state.peers.get_mut(&self.guid) {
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
    // Who the current target turned out to be, when it named nobody.
    learned: Option<String>,
    backoff: Backoff,
    // No dial before this.
    retry_at: Option<tokio::time::Instant>,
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

        if let Some(watched) = self.watched(&target) {
            let reason = self.wait(watched.link.closed()).await?;
            self.link_ended(&watched, &reason);
            return Ok(());
        }

        if let Some(at) = self.retry_at {
            self.wait(tokio::time::sleep_until(at)).await?;
            self.retry_at = None;
            // Look again: a link to the peer may have come meanwhile.
            return Ok(());
        }

        let shared = self.shared.clone();
        let result = self.wait(shared.dial(&target)).await?;
        let link = match result {
            Ok(link) => link,
            Err(err) => {
                let delay = self.backoff.next();
                tracing::debug!(address = %target.address, ?delay, "link dial failed: {err}");
                self.retry_at = Some(tokio::time::Instant::now() + delay);
                return Ok(());
            }
        };

        let reached = link.peer().machine_guid.clone();
        match &target.expect {
            Some(expect) if !expect.eq_ignore_ascii_case(&reached) => {
                tracing::info!(
                    address = %target.address,
                    expected = %expect,
                    peer = %reached,
                    "the dial reached another node; its link is kept under its own machine GUID"
                );
            }
            Some(_) => {}
            None => self.learned = Some(reached),
        }

        match self.shared.adopt(link, None) {
            Ok(held) => self.ours = Some(held),
            Err(err) => {
                // The far node's link is kept; its end is what to wait for.
                let delay = self.backoff.next();
                tracing::debug!(address = %target.address, "dialled link not kept: {err}");
                self.retry_at = Some(tokio::time::Instant::now() + delay);
            }
        }
        Ok(())
    }

    /// The link whose end the loop waits for, if one exists: the link to the
    /// expected node, in either direction, or else the link it dialled.
    fn watched(&mut self, target: &DialTarget) -> Option<Held> {
        let expected = match &target.expect {
            Some(expect) => Some(expect.to_ascii_lowercase()),
            None => self.learned.clone(),
        };
        if let Some(guid) = expected
            && let Some(held) = self.shared.held(&guid)
        {
            return Some(held);
        }

        if let Some(ours) = &self.ours
            && self.shared.is_held(ours)
        {
            return Some(ours.clone());
        }
        self.ours = None;
        None
    }

    fn link_ended(&mut self, ended: &Held, reason: &Closed) {
        // The task that watches the link may not have run yet.
        self.shared.remove(ended, reason);
        if self.ours.as_ref().is_some_and(|o| o.id == ended.id) {
            self.ours = None;
        }

        // A newer link to the same peer replaced it: wait for that one.
        if self.shared.held(&ended.guid).is_some() {
            return;
        }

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

        self.learned = None;
        self.backoff.reset();
        self.retry_at = None;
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
            tonic::service::Routes::default(),
            Arc::new(crate::NoRoutes),
            ManagerConfig::default(),
        )
    }

    // Two links between the same two nodes: L_s, dialled by the smaller
    // GUID, and L_l, dialled by the larger. Whichever is held when the other
    // comes, each end keeps L_s. The local GUID's case does not matter.
    #[test]
    fn tie_rule_keeps_the_same_link_on_both_ends() {
        use Decision::{Keep, Refuse};
        use Direction::{Accepted, Dialled};

        for (small_local, large_local) in [(SMALL, LARGE), (&*SMALL.to_uppercase(), LARGE)] {
            let small = manager(small_local).handle.shared.clone();
            let large = manager(large_local).handle.shared.clone();

            // On the smaller end, L_s is Dialled and L_l Accepted.
            assert_eq!(small.decide(LARGE, Some(Accepted), Dialled), Keep);
            assert_eq!(small.decide(LARGE, Some(Dialled), Accepted), Refuse);
            // On the larger end, L_s is Accepted and L_l Dialled.
            assert_eq!(large.decide(SMALL, Some(Dialled), Accepted), Keep);
            assert_eq!(large.decide(SMALL, Some(Accepted), Dialled), Refuse);
        }

        let shared = manager(SMALL).handle.shared.clone();
        assert_eq!(shared.decide(LARGE, None, Dialled), Keep);
        assert_eq!(shared.decide(LARGE, None, Accepted), Keep);
        assert_eq!(shared.decide(LARGE, Some(Dialled), Dialled), Keep);
        assert_eq!(shared.decide(LARGE, Some(Accepted), Accepted), Refuse);
    }

    // A setup that passed admission and then failed or was cancelled drops
    // its gate, and with it the reservation.
    #[test]
    fn reservation_is_released_when_dropped() {
        let manager = manager(SMALL);
        let shared = manager.handle.shared.clone();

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
        assert!(shared.lock().peers.is_empty());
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
