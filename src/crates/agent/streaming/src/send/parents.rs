// SPDX-License-Identifier: GPL-3.0-or-later
//! Which parent gets a host. The rules of C:
//!
//! - A parent that is where the host comes from is never used, except that a virtual node may move here: then it is asked
//!   again later. A parent that is before us in the path of the host is not used by this connection of the host.
//! - The parents that have the most recent samples of the host come first, because they need the least replication. Those
//!   that differ by less than two minutes are equal, and are tried in random order.
//! - A parent that took the connection but did not answer the question comes after all that did: it may still take the host.
//!   For a minute no host asks it again, because every question that gets no answer costs seconds.
//! - A parent that failed is left alone for a while, and one that is unreachable also by all other hosts. The waits are
//!   random, so that many children do not come back together.
//! - Unlike C: a parent that had the host for a while and then is not there, or is starting, is most likely restarting.
//!   For some minutes it is tried again within the `reconnect delay`.

use std::{
    collections::HashMap,
    time::{Duration, Instant, SystemTime},
};

use nd_base::Seconds;
use nd_stream_proto::handshake::HandshakeReason;
use parking_lot::Mutex;

use super::{
    address::Address,
    connect::ConnectError,
    probe::{IngestStatus, IngestType, ProbeError, StreamInfo},
};

/// Parents whose newest samples are this close are equal.
const SIMILAR: Seconds = 120;
/// No wait is shorter, whatever the configuration says.
const WAIT_MIN: u32 = 5;
/// Doubling stops here: 64 minutes, cut to the limits below.
const BACKOFFS: u32 = 7;
/// In seconds. So long after the loss of a connection that had lasted, a parent that is away is taken to be restarting.
const RESTART: u32 = 300;
const AN_HOUR: u32 = 3600;
/// In seconds. So long nobody asks a parent that did not answer.
const SILENT: u32 = 60;

/// Why a parent is not used at all.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ban {
    /// The host is collected there.
    Origin,
    /// It sends the host to us, directly or not.
    BeforeUs,
}

/// How the last selection ordered a parent. Counted from one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rank {
    /// Parents of one batch are equal.
    pub batch: usize,
    pub order: usize,
    /// The place in the batch is by chance.
    pub random: bool,
}

/// What users see of one parent.
#[derive(Clone, Debug, PartialEq)]
pub struct ParentStatus {
    /// As configured, with `:SSL`.
    pub destination: String,
    pub attempts: u32,
    pub since: Option<SystemTime>,
    pub last_handshake: HandshakeReason,
    pub next_check: Option<SystemTime>,
    pub ban: Option<Ban>,
    /// It does not answer to any host now.
    pub is_blocked: bool,
    pub rank: Option<Rank>,
    /// It said what it has of the host.
    pub has_info: bool,
    /// The last selection did not consider it.
    pub is_skipped: bool,
}

/// What the last selection found out about a parent.
#[derive(Clone, Copy, Debug)]
enum Probe {
    /// No choice: not asked, not answered yet, refused by us, or the connection to it failed.
    Skipped { has_info: bool },
    /// It took the connection and did not answer. The last choice.
    Silent,
    /// It answered, but not what was asked. Also before the first selection.
    NoInfo,
    /// `last_time` is that of its newest sample of the host.
    Info { last_time: Seconds },
}

impl Probe {
    fn has_info(self) -> bool {
        matches!(self, Self::Info { .. } | Self::Skipped { has_info: true })
    }
    fn is_skipped(self) -> bool {
        matches!(self, Self::Skipped { .. })
    }
    /// Whether it is silent, and its newest sample. None for one that is no choice.
    fn choice(self) -> Option<(bool, Seconds)> {
        match self {
            Self::Skipped { .. } => None,
            Self::Silent => Some((true, 0)),
            Self::NoInfo => Some((false, 0)),
            Self::Info { last_time } => Some((false, last_time)),
        }
    }
}

#[derive(Debug)]
struct Parent {
    id: usize,
    address: Address,
    reason: HandshakeReason,
    since: Option<SystemTime>,
    postponed: Option<Instant>,
    ban: Option<Ban>,
    attempts: u32,
    /// Times in a row that it said it collects our virtual node.
    collects_too: u32,
    /// When the last connection to it was made.
    connected: Option<Instant>,
    /// Until when it is taken to be restarting if it is away, and the `reconnect delay`.
    restarting: Option<(Instant, u32)>,
    nodes: u64,
    rank: Option<Rank>,
    probe: Probe,
}

/// The parents of one host. Names a parent by its number, because their order changes.
#[derive(Debug)]
pub(crate) struct Parents {
    list: Vec<Parent>,
    current: Option<usize>,
    clock: Waits,
}

/// How long a second of waiting is; tests make it shorter.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Waits(pub Duration);

impl Waits {
    pub fn seconds(self, count: u32) -> Duration {
        self.0.saturating_mul(count)
    }
    /// From half of the `reconnect delay` to all of it.
    fn within(self, delay: u32) -> Instant {
        let half = self.seconds(delay.max(WAIT_MIN)) / 2;
        let now = Instant::now();
        now.checked_add(half + half.mul_f64(random_part()))
            .unwrap_or(now)
    }
    fn random(self, min: u32, max: u32) -> Instant {
        let min = min.max(WAIT_MIN);
        let spread = self.seconds(max.max(min) - min);
        let wait = self.seconds(min) + spread.mul_f64(random_part());
        let now = Instant::now();
        now.checked_add(wait).unwrap_or(now)
    }
}

/// From 0 to 1. The generator of UUIDs is the only source of random numbers we need.
fn random_part() -> f64 {
    let (high, _) = uuid::Uuid::new_v4().as_u64_pair();
    f64::from((high >> 32) as u32) / f64::from(u32::MAX)
}

/// What one host found out about parents and all others should know for some time, by their entry in the configuration.
#[derive(Debug, Default)]
pub(crate) struct KnownParents {
    /// No host should try them now.
    pub blocked: Marks,
    /// They do not answer questions, but may take hosts.
    silent: Marks,
}

#[derive(Debug, Default)]
pub(crate) struct Marks(Mutex<HashMap<String, Instant>>);

impl Marks {
    fn mark(&self, address: &Address, time: Duration) {
        let now = Instant::now();
        let mut all = self.0.lock();
        all.retain(|_, until| *until > now);
        all.insert(address.text.clone(), now.checked_add(time).unwrap_or(now));
    }
    fn has(&self, address: &Address, now: Instant) -> bool {
        self.0
            .lock()
            .get(&address.text)
            .is_some_and(|until| *until > now)
    }
}

/// What a selection found out about the host itself.
pub(crate) struct Place {
    pub is_virtual: bool,
    /// Whether an agent is before us in the path of the host.
    pub is_before_us: Box<dyn Fn(uuid::Uuid) -> bool + Send>,
}

impl Parents {
    pub fn new(addresses: Vec<Address>, clock: Waits) -> Self {
        let list = addresses
            .into_iter()
            .enumerate()
            .map(|(id, address)| Parent {
                id,
                address,
                reason: HandshakeReason::NEVER,
                since: None,
                postponed: None,
                connected: None,
                restarting: None,
                ban: None,
                attempts: 0,
                collects_too: 0,
                nodes: 0,
                rank: None,
                probe: Probe::NoInfo,
            })
            .collect();
        Self {
            list,
            current: None,
            clock,
        }
    }
    /// Before the first connection: all wait a little, so that the path of the host can arrive first and many hosts do not
    /// connect together.
    pub fn reset(&mut self, reason: HandshakeReason, reconnect_delay: u32) {
        let until = self
            .clock
            .random(reconnect_delay / 2, reconnect_delay.saturating_add(5));
        for parent in &mut self.list {
            parent.postponed = Some(until);
            parent.reason = reason;
            if parent.ban == Some(Ban::BeforeUs) {
                parent.ban = None;
            }
        }
    }

    fn get(&mut self, id: usize) -> Option<&mut Parent> {
        self.list.iter_mut().find(|parent| parent.id == id)
    }
    pub fn address(&self, id: usize) -> Option<Address> {
        let parent = self.list.iter().find(|parent| parent.id == id)?;
        Some(parent.address.clone())
    }

    /// Starts a selection. The answer is whom to ask what it has. Those that would not answer are candidates already.
    pub fn begin(&mut self, known: &KnownParents) -> Vec<usize> {
        let now = Instant::now();
        let blocked = &known.blocked;
        let mut candidates = Vec::new();
        for parent in &mut self.list {
            parent.rank = None;
            parent.probe = Probe::Skipped { has_info: false };
            if parent.ban.is_none() && !parent.waits(now) && !blocked.has(&parent.address, now) {
                parent.reason = HandshakeReason::CONNECTING;
                if known.silent.has(&parent.address, now) {
                    parent.probe = Probe::Silent;
                } else {
                    candidates.push(parent.id);
                }
            }
        }
        candidates
    }

    /// Takes the answer of a parent. True when the parent stays a candidate.
    pub fn answered(
        &mut self,
        id: usize,
        answer: Result<StreamInfo, ProbeError>,
        place: &Place,
        known: &KnownParents,
    ) -> bool {
        let clock = self.clock;
        let Some(parent) = self.get(id) else {
            return false;
        };
        let info = match answer {
            Ok(info) => info,
            Err(ProbeError::Connect(error)) => {
                parent.failed(error, clock, &known.blocked);
                return false;
            }
            Err(ProbeError::Silent(reason)) => {
                known.silent.mark(&parent.address, clock.seconds(SILENT));
                parent.reason = reason;
                parent.probe = Probe::Silent;
                return true;
            }
            Err(ProbeError::NoInfo { reason, nodes }) => {
                parent.reason = reason;
                parent.nodes = nodes;
                parent.probe = Probe::NoInfo;
                return true;
            }
        };
        parent.probe = Probe::Info {
            last_time: info.last_time,
        };
        parent.reason = HandshakeReason::NEVER;
        parent.nodes = info.nodes;
        let collects_too = std::mem::take(&mut parent.collects_too);
        let hour = (AN_HOUR, 2 * AN_HOUR);
        let refusal = match (info.ingest_type, info.ingest_status) {
            (IngestType::Localhost, _) if place.is_virtual => {
                Some((HandshakeReason::PARENT_IS_LOCALHOST, hour, None))
            }
            (IngestType::Virtual, _) if place.is_virtual => {
                parent.collects_too = collects_too.saturating_add(1);
                let times = 1 << collects_too.min(BACKOFFS);
                let wait = (AN_HOUR.min(30 * times), (2 * AN_HOUR).min(60 * times));
                Some((HandshakeReason::VNODE_IS_LOCAL, wait, None))
            }
            (IngestType::Localhost | IngestType::Virtual, _) => {
                let reason = HandshakeReason::PARENT_IS_LOCALHOST;
                Some((reason, hour, Some(Ban::Origin)))
            }
            (_, IngestStatus::Initializing) => {
                Some((HandshakeReason::INITIALIZING, (30, 60), None))
            }
            (_, IngestStatus::Receiving) if (place.is_before_us)(info.host_id) => {
                let reason = HandshakeReason::ALREADY_CONNECTED;
                Some((reason, hour, Some(Ban::BeforeUs)))
            }
            _ => None,
        };
        if let Some((reason, (min, max), ban)) = refusal {
            tracing::info!(
                parent = parent.address.text,
                "not streaming to this parent: {}",
                reason.name()
            );
            let mut until = clock.random(min, max);
            if reason == HandshakeReason::INITIALIZING {
                until = parent.sooner(clock, until);
            }
            parent.refuse(reason, until);
            parent.ban = ban;
        }
        refusal.is_none()
    }

    /// Orders the candidates, best first.
    pub fn rank(&mut self) -> Vec<usize> {
        let mut order: Vec<_> = self
            .list
            .iter()
            .filter_map(|parent| {
                let (is_silent, last_time) = parent.probe.choice()?;
                let order = (is_silent, std::cmp::Reverse(last_time));
                Some((order, parent.since, parent.attempts, parent.id))
            })
            .collect();
        order.sort();
        let mut ranked = Vec::with_capacity(order.len());
        let mut batch = 0;
        while let Some(&((is_silent, newest), ..)) = order.first() {
            batch += 1;
            let similar = order.iter().take_while(|((silent, time), ..)| {
                *silent == is_silent && newest.0 - time.0 <= SIMILAR
            });
            let similar = similar.count();
            let mut equals: Vec<_> = order.drain(..similar).map(|(.., id)| id).collect();
            if similar > 1 {
                equals.sort_by_cached_key(|_| uuid::Uuid::new_v4());
            }
            for id in equals {
                ranked.push(id);
                let rank = Rank {
                    batch,
                    order: ranked.len(),
                    random: similar > 1,
                };
                if let Some(parent) = self.get(id) {
                    parent.rank = Some(rank);
                }
            }
        }
        ranked
    }

    pub fn attempt(&mut self, id: usize) {
        if let Some(parent) = self.get(id) {
            parent.since = Some(SystemTime::now());
            parent.attempts = parent.attempts.saturating_add(1);
        }
    }
    pub fn connect_failed(&mut self, id: usize, error: ConnectError, known: &KnownParents) {
        let clock = self.clock;
        if let Some(parent) = self.get(id) {
            parent.failed(error, clock, &known.blocked);
        }
    }
    /// The parent goes to the end of the list, so that a parent that refuses after it connected does not keep the others
    /// from their turn.
    pub fn connected(&mut self, id: usize) {
        if let Some(at) = self.list.iter().position(|parent| parent.id == id) {
            let mut parent = self.list.remove(at);
            parent.connected = Some(Instant::now());
            self.list.push(parent);
            self.current = Some(id);
        }
    }
    /// The handshake ended, well or not, or the connection did.
    pub fn conclude(&mut self, reason: HandshakeReason, retry_after: u32) {
        let clock = self.clock;
        let mut until = clock.random(WAIT_MIN, retry_after);
        if let Some(parent) = self.current.and_then(|id| self.get(id)) {
            if reason == HandshakeReason::INITIALIZING {
                until = parent.sooner(clock, until);
            }
            parent.postponed = Some(until);
            parent.reason = reason;
        }
    }
    /// The stream was stopped: that is now the last that is known of every parent.
    pub fn stopped(&mut self, reason: HandshakeReason) {
        self.disconnected(reason);
        for parent in &mut self.list {
            parent.reason = reason;
            parent.postponed = None;
        }
    }
    /// A connection that worked has ended. The wait that started with it stays, as in C: a connection that lasted is made again at once,
    /// and a parent that cuts each one soon after it took it is not tried more often than the `reconnect delay` allows.
    pub fn lost(&mut self, reason: HandshakeReason, reconnect_delay: u32) {
        // it may still hold the connection, and would refuse a new one for up to 2 minutes, saying that it has the host already
        let clock = self.clock;
        let now = Instant::now();
        let pause = now.checked_add(clock.seconds(1));
        if let Some(parent) = self.current.and_then(|id| self.get(id)) {
            parent.postponed = parent.postponed.max(pause);
            let lasted = clock.seconds(reconnect_delay.max(WAIT_MIN));
            if parent.connected.is_some_and(|at| at.elapsed() >= lasted) {
                let until = now.checked_add(clock.seconds(RESTART));
                parent.restarting = until.map(|until| (until, reconnect_delay));
            }
        }
        self.disconnected(reason);
        // the path has changed, so who is before us is judged again
        for parent in &mut self.list {
            if parent.ban == Some(Ban::BeforeUs) {
                parent.ban = None;
            }
        }
    }
    pub fn disconnected(&mut self, reason: HandshakeReason) {
        if let Some(parent) = self.current.take().and_then(|id| self.get(id)) {
            parent.reason = reason;
            parent.since = Some(SystemTime::now());
        }
    }

    /// The time of the next selection; None when no parent can ever be used by this connection of the host.
    pub fn next_check(&self, known: &KnownParents) -> Option<Instant> {
        let now = Instant::now();
        let all = known.blocked.0.lock();
        self.list
            .iter()
            .filter(|parent| parent.ban.is_none())
            .map(|parent| {
                let block = all.get(&parent.address.text).copied();
                parent.postponed.max(block).unwrap_or(now)
            })
            .min()
    }
    pub fn reason_of(&self, id: usize) -> Option<HandshakeReason> {
        let parent = self.list.iter().find(|parent| parent.id == id)?;
        Some(parent.reason)
    }
    /// Why a parent that may be used later is not used now.
    pub fn reason(&self) -> Option<HandshakeReason> {
        self.list
            .iter()
            .rev()
            .find(|parent| parent.ban.is_none())
            .map(|parent| parent.reason)
    }

    pub fn status(&self, known: &KnownParents) -> Vec<ParentStatus> {
        let (now, now_wall) = (Instant::now(), SystemTime::now());
        self.list
            .iter()
            .map(|parent| ParentStatus {
                destination: parent.address.full(),
                attempts: parent.attempts.saturating_add(1),
                since: parent.since,
                last_handshake: parent.reason,
                next_check: parent
                    .postponed
                    .and_then(|until| until.checked_duration_since(now))
                    .and_then(|wait| now_wall.checked_add(wait)),
                ban: parent.ban,
                is_blocked: known.blocked.has(&parent.address, now),
                rank: parent.rank,
                has_info: parent.probe.has_info(),
                is_skipped: parent.probe.is_skipped(),
            })
            .collect()
    }
}

impl Parent {
    fn waits(&self, now: Instant) -> bool {
        self.postponed.is_some_and(|until| until > now)
    }
    /// The reconnect delay, while the parent is taken to be restarting.
    fn restart_delay(&self) -> Option<u32> {
        let (until, delay) = self.restarting?;
        (until > Instant::now()).then_some(delay)
    }
    /// A restarting parent is not waited for as long as one that is away for other reasons.
    fn sooner(&self, clock: Waits, long: Instant) -> Instant {
        match self.restart_delay() {
            Some(delay) => long.min(clock.within(delay)),
            None => long,
        }
    }
    fn refuse(&mut self, reason: HandshakeReason, until: Instant) {
        let has_info = self.probe.has_info();
        self.probe = Probe::Skipped { has_info };
        self.reason = reason;
        self.since = Some(SystemTime::now());
        self.postponed = Some(until);
    }
    fn failed(&mut self, error: ConnectError, clock: Waits, blocked: &Marks) {
        let timeout_max = if self.nodes < 10 { 600 } else { 900 };
        let (reason, min, max, block) = match error {
            ConnectError::Refused => (HandshakeReason::CONNECTION_REFUSED, 30, 60, 30),
            ConnectError::Resolve => (HandshakeReason::CANT_RESOLVE_HOSTNAME, 30, 60, 30),
            ConnectError::NoHost => (HandshakeReason::NO_HOST_IN_DESTINATION, 30, 60, 30),
            ConnectError::Timeout => (HandshakeReason::CONNECT_TIMEOUT, 300, timeout_max, 300),
            ConnectError::Certificate(_) => (HandshakeReason::INVALID_CERTIFICATE, 300, 600, 300),
            ConnectError::Tls => (HandshakeReason::SSL_ERROR, 60, 180, 60),
            ConnectError::Other => (HandshakeReason::INTERNAL_ERROR, 30, 60, 0),
        };
        tracing::warn!(
            parent = self.address.text,
            "cannot connect to a parent for streaming: {error}"
        );
        let mut until = clock.random(min, max);
        let mut block = clock.seconds(block);
        // nobody listens, which is how a restart looks
        let is_away = matches!(
            error,
            ConnectError::Refused | ConnectError::Timeout | ConnectError::Resolve
        );
        if is_away && let Some(delay) = self.restart_delay() {
            until = self.sooner(clock, until);
            // the shortest wait of the host itself, so that the other hosts do not keep it away
            block = block.min(clock.seconds(delay.max(WAIT_MIN)) / 2);
        }
        self.refuse(reason, until);
        if !block.is_zero() {
            blocked.mark(&self.address, block);
        }
    }
}

#[cfg(test)]
mod tests {
    use uuid::Uuid;

    use super::*;
    use crate::send::address::parse_list;

    const PARENT: Uuid = Uuid::from_u128(9);

    fn info(last_time: Seconds) -> StreamInfo {
        StreamInfo {
            host_id: PARENT,
            nodes: 1,
            last_time,
            ingest_type: IngestType::Other,
            ingest_status: IngestStatus::Other,
        }
    }
    fn place(is_virtual: bool, before_us: bool) -> Place {
        Place {
            is_virtual,
            is_before_us: Box::new(move |id| before_us && id == PARENT),
        }
    }
    fn parents(list: &str) -> (Parents, KnownParents) {
        let clock = Waits(Duration::from_secs(1));
        (
            Parents::new(parse_list(list), clock),
            KnownParents::default(),
        )
    }
    /// The seconds until the next check of the only parent.
    fn wait(parents: &Parents) -> f64 {
        let until = parents.list[0].postponed.unwrap();
        until.duration_since(Instant::now()).as_secs_f64()
    }

    #[test]
    fn the_newest_samples_come_first() {
        let (mut parents, known) = parents("a b c d");
        assert_eq!(parents.begin(&known), [0, 1, 2, 3]);
        for (id, last_time) in [(0, 0), (1, 1000), (2, 5000), (3, 1100)] {
            assert!(parents.answered(id, Ok(info(last_time)), &place(false, false), &known));
        }
        let mut seen = std::collections::BTreeSet::new();
        for _ in 0..200 {
            let order = parents.rank();
            assert_eq!((order[0], order[3]), (2, 0));
            seen.insert(order);
        }
        assert_eq!(seen.len(), 2, "equal ones are shuffled");
        let ranks: Vec<_> = parents.list.iter().map(|p| p.rank.unwrap()).collect();
        assert_eq!(
            ranks.iter().map(|r| r.batch).collect::<Vec<_>>(),
            [3, 2, 1, 2]
        );
        let random: Vec<_> = ranks.iter().map(|r| r.random).collect();
        assert_eq!(random, [false, true, false, true]);
    }

    #[test]
    fn a_parent_without_an_answer_to_the_question_stays() {
        let (mut parents, known) = parents("a b");
        parents.begin(&known);
        let no_info = ProbeError::NoInfo {
            reason: HandshakeReason::NO_STREAM_INFO,
            nodes: 0,
        };
        assert!(parents.answered(0, Err(no_info), &place(false, false), &known));
        assert!(parents.answered(1, Ok(info(1000)), &place(false, false), &known));
        assert_eq!(parents.rank(), [1, 0]);
    }

    #[test]
    fn a_silent_parent_is_the_last_choice() {
        let (mut parents, known) = parents("a b c");
        assert_eq!(parents.begin(&known), [0, 1, 2]);
        let silent = ProbeError::Silent(HandshakeReason::CONNECT_TIMEOUT);
        let no_info = ProbeError::NoInfo {
            reason: HandshakeReason::NO_STREAM_INFO,
            nodes: 0,
        };
        let place = place(false, false);
        for _ in 0..50 {
            assert!(parents.answered(0, Err(silent.clone()), &place, &known));
            assert!(parents.answered(1, Err(no_info.clone()), &place, &known));
            assert!(parents.answered(2, Ok(info(1000)), &place, &known));
            assert_eq!(parents.rank(), [2, 1, 0]);
        }
        assert!(!parents.status(&known)[0].is_blocked);
        // it is not asked again, by nobody, but stays a choice
        let (mut other, _) = self::parents("a");
        assert!(other.begin(&known).is_empty());
        assert_eq!(other.rank(), [0]);
        assert!(other.next_check(&known).unwrap() <= Instant::now());
    }

    #[test]
    fn origins_and_loops_are_refused() {
        let origin = StreamInfo {
            ingest_type: IngestType::Virtual,
            ..info(5)
        };
        let (mut a, known) = parents("a");
        a.begin(&known);
        assert!(!a.answered(0, Ok(origin.clone()), &place(false, false), &known));
        assert_eq!(a.next_check(&known), None);
        a.reset(HandshakeReason::NEVER, 15);
        assert_eq!(a.next_check(&known), None, "an origin stays one");

        // our own virtual node: ask again, later each time
        let (mut a, known) = parents("a");
        for (min, max) in [(30.0, 60.0), (60.0, 120.0), (120.0, 240.0)] {
            assert!(!a.answered(0, Ok(origin.clone()), &place(true, false), &known));
            assert!((min - 1.0..=max).contains(&wait(&a)), "{}", wait(&a));
        }
        for _ in 0..40 {
            a.answered(0, Ok(origin.clone()), &place(true, false), &known);
        }
        assert!((3599.0..=7200.0).contains(&wait(&a)));

        let online = StreamInfo {
            ingest_status: IngestStatus::Receiving,
            ..info(5)
        };
        let (mut a, known) = parents("a");
        assert!(a.answered(0, Ok(online.clone()), &place(false, false), &known));
        assert!(!a.answered(0, Ok(online), &place(false, true), &known));
        assert_eq!(a.next_check(&known), None);
        a.reset(HandshakeReason::NEVER, 15);
        assert!(a.next_check(&known).is_some());
    }

    #[test]
    fn failures_postpone_and_block() {
        let (mut a, known) = parents("a:1 b:1");
        a.begin(&known);
        a.connect_failed(0, ConnectError::Refused, &known);
        assert!((29.0..=60.0).contains(&wait(&a)));
        // other hosts leave it alone too
        let (mut other, _) = parents("b:1 a:1 c:1");
        assert_eq!(other.begin(&known), [0, 2]);
        assert_eq!(a.begin(&known), [1]);
        assert!(a.status(&known)[0].is_blocked);
        a.list[0].nodes = 50;
        for _ in 0..50 {
            a.connect_failed(0, ConnectError::Timeout, &known);
            assert!((299.0..=900.0).contains(&wait(&a)));
        }
    }

    #[test]
    fn a_lost_connection_keeps_the_wait_that_started_with_it() {
        let (mut a, known) = parents("a b");
        a.connected(0);
        a.conclude(HandshakeReason::CONNECTED, 30);
        a.lost(HandshakeReason::CLOSED_BY_REMOTE, 30);
        // the other one was never tried, so it is free
        assert_eq!(a.begin(&known), [1]);
        let wait = a.list[1].postponed.unwrap() - Instant::now();
        assert!((4.0..=30.0).contains(&wait.as_secs_f64()), "{wait:?}");
        assert_eq!(a.reason(), Some(HandshakeReason::CLOSED_BY_REMOTE));
    }

    /// The data and the alerts of a host wait at the parent for its return.
    #[test]
    fn a_connection_that_lasted_is_made_again_at_once() {
        let (mut a, _) = parents("a");
        a.connected(0);
        a.list[0].connected = Instant::now().checked_sub(Duration::from_secs(60));
        a.conclude(HandshakeReason::CONNECTED, 2000);
        // the wait that was chosen at the handshake is over by now
        a.list[0].postponed = Some(Instant::now());
        a.lost(HandshakeReason::CLOSED_BY_REMOTE, 30);
        // only the second in which the parent may still hold the connection
        assert!(wait(&a) <= 1.0, "{}", wait(&a));
    }

    #[test]
    fn a_parent_that_restarts_is_not_waited_for_long() {
        // `lasted` is how long ago the connection was made
        let after = |lasted: u64| {
            let (mut a, known) = parents("a");
            a.connected(0);
            a.list[0].connected = Instant::now().checked_sub(Duration::from_secs(lasted));
            a.conclude(HandshakeReason::CONNECTED, 15);
            a.lost(HandshakeReason::CLOSED_BY_REMOTE, 15);
            (a, known)
        };
        let (mut a, known) = after(60);
        for error in [ConnectError::Refused, ConnectError::Timeout] {
            a.connect_failed(0, error, &known);
            assert!((7.0..=15.0).contains(&wait(&a)), "{}", wait(&a));
        }
        a.current = Some(0);
        a.conclude(HandshakeReason::INITIALIZING, 30);
        assert!((4.0..=15.0).contains(&wait(&a)), "{}", wait(&a));
        // its own reasons keep the long waits
        for _ in 0..20 {
            a.conclude(HandshakeReason::BUSY_TRY_LATER, 120);
            if wait(&a) > 15.0 {
                break;
            }
        }
        assert!(wait(&a) > 15.0, "{}", wait(&a));
        a.connect_failed(0, ConnectError::Certificate("old".into()), &known);
        assert!((299.0..=600.0).contains(&wait(&a)));
        // after some minutes it is away like any other
        a.list[0].restarting = Some((Instant::now(), 15));
        a.connect_failed(0, ConnectError::Refused, &known);
        assert!((29.0..=60.0).contains(&wait(&a)));

        // one that is cut soon after it took the host is not restarting
        let (mut a, known) = after(1);
        a.connect_failed(0, ConnectError::Refused, &known);
        assert!((29.0..=60.0).contains(&wait(&a)));
    }

    #[test]
    fn the_one_that_connected_goes_last() {
        let (mut a, _) = parents("a b");
        a.connected(0);
        a.conclude(HandshakeReason::DENIED, 60);
        assert_eq!(a.list[1].reason, HandshakeReason::DENIED);
        assert_eq!(a.list[0].reason, HandshakeReason::NEVER);
        assert_eq!(a.reason(), Some(HandshakeReason::DENIED));
    }
}
