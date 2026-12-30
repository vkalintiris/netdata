// SPDX-License-Identifier: GPL-3.0-or-later
//! What the connection is doing, and the only place that changes it.
//!
//! There is a [`Session`] or there is none, and a session goes through three stages. This is what others see:
//!
//! | session   | [`Cloud::send`] | [`Link::online`] | [`Cloud::has_topic`] |
//! |-----------|-----------------|------------------|----------------------|
//! | none      | `Offline`       | no               | no                   |
//! | `Opening` | `Offline`       | no               | yes                  |
//! | `Online`  | goes out        | yes              | yes                  |
//! | `Closing` | `Offline`       | yes              | yes                  |
//!
//! `Opening` and `Closing` are there because Cloud has to get the hello before all else, and nothing after the goodbye.
//! The link stays up during the goodbye, so that who waits for its end knows that Cloud was told.
//!
//! Only the task of the connection takes a [`Step`], with [`Shared::advance`]:
//!
//! | step     | from               | to        | when                                                                 |
//! |----------|--------------------|-----------|----------------------------------------------------------------------|
//! | `Open`   | none               | `Opening` | MQTT is connected                                                    |
//! | `Online` | `Opening`          | `Online`  | the hello is on its way                                              |
//! | `Close`  | `Online`           | `Closing` | Cloud asks for it, no answer to a ping, another claim or address, the daemon stops |
//! | `End`    | `Closing`          | none      | the goodbye was acknowledged, or took too long                       |
//! | `End`    | `Online`           | none      | the socket broke or the server closed it: there is no goodbye        |
//! | `End`    | `Opening`, any     | none      | the task panicked; it starts again after a pause                     |
//! | `End`    | none               | none      | an attempt failed, or cannot be made: only the reason changes        |
//!
//! What does not depend on the session: the claim, which others change at any time (the task sees it in
//! [`Control`](crate::Control) and ends a session that was made for another one); and a ban, which Cloud says and a reload
//! lifts. A banned agent still tries, and can be online. A delay that Cloud asks for is for one [`Target`].
//!
//! [`Cloud::send`]: crate::Cloud::send
//! [`Cloud::has_topic`]: crate::Cloud::has_topic

use std::time::Duration;

use nd_cloud_proto::Topic;
use tokio::time::Instant;
use uuid::Uuid;

use crate::auth::{Refusal, Topics};
use crate::link::Target;
use crate::status::AclkStatus;
use crate::{Link, Shared, epoch_seconds, lock};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stage {
    Opening,
    Online,
    Closing,
}

pub(crate) struct Session {
    stage: Stage,
    /// What it was made with.
    target: Target,
    topics: Topics,
}

impl Session {
    pub(crate) fn new(target: Target, topics: Topics) -> Self {
        Self {
            stage: Stage::Opening,
            target,
            topics,
        }
    }

    pub(crate) fn subscribe(&self, client: &nd_mqtt::Client) {
        for topic in [Topic::Command, Topic::CommandV1] {
            if let Some(path) = self.topics.get(&topic)
                && let Err(e) = client.subscribe(path)
            {
                tracing::error!("ACLK: cannot subscribe to {path}: {e}");
            }
        }
        for path in self.topics.values() {
            client.set_topic_alias(path);
        }
    }
}

/// See the table at the top. The reason is what users are told from then on; without one the old reason stays.
pub(crate) enum Step {
    Open { id: u64, session: Session },
    Online { after_ping_timeout: bool },
    Close(Option<AclkStatus>),
    End(Option<AclkStatus>),
}

/// For those who ask how the connection is. It decides nothing, but for `pubacks`.
#[derive(Default)]
pub(crate) struct History {
    /// The Cloud URL of the last attempt.
    pub(crate) base_url: Option<String>,
    /// Sessions since the start.
    pub(crate) connections: u64,
    pub(crate) last_connect: i64,
    pub(crate) last_connect_puback: i64,
    pub(crate) last_disconnect: i64,
    pub(crate) next_attempt: i64,
    pub(crate) last_backoff: Duration,
    /// Of this session, or the last one. As the next two.
    pub(crate) pubacks: u64,
    pub(crate) received: u64,
    pub(crate) publish_latency: Duration,
}

pub(crate) struct State {
    pub(crate) claim_id: Option<Uuid>,
    /// Why there is no claim.
    pub(crate) claim_failure: Option<String>,
    pub(crate) banned: bool,
    /// Cloud wants no attempt with this target before. Another claim or address does not wait for it.
    blocked: Option<(Target, Instant)>,
    pub(crate) history: History,
    session: Option<Session>,
    /// Of this session, or the last one: an answer to a query that outlived its session still names one.
    session_id: u64,
    /// Why the connection is as it is.
    reason: AclkStatus,
}

/// How many acknowledged publishes make a connection stable.
pub(crate) const STABLE_PUBACKS: u64 = 3;

impl State {
    pub(crate) fn new() -> Self {
        Self {
            claim_id: None,
            claim_failure: None,
            banned: false,
            blocked: None,
            history: History::default(),
            session: None,
            session_id: 0,
            reason: AclkStatus::OFFLINE,
        }
    }

    /// Others may send.
    pub(crate) fn online(&self) -> bool {
        self.stage() == Some(Stage::Online)
    }

    /// Online, and the session was made with this.
    pub(crate) fn online_with(&self, target: &Target) -> bool {
        self.online() && self.session.as_ref().is_some_and(|s| s.target == *target)
    }

    pub(crate) fn topic(&self, topic: Topic) -> Option<&str> {
        let session = self.session.as_ref()?;
        session.topics.get(&topic).map(String::as_str)
    }

    pub(crate) fn session_id(&self) -> u64 {
        self.session_id
    }

    pub(crate) fn reason(&self) -> AclkStatus {
        self.reason
    }

    fn stage(&self) -> Option<Stage> {
        self.session.as_ref().map(|session| session.stage)
    }

    /// What Cloud dictated to the one who came with `target`. The agent can have another claim by now, which is not banned.
    pub(crate) fn obey(&mut self, target: &Target, refusal: Refusal) {
        self.banned |= refusal.ban && self.claim_id == Some(target.claim_id);
        if let Some(seconds) = refusal.retry_delay_s {
            let until = Instant::now().checked_add(Duration::from_secs(seconds));
            self.blocked = until.map(|until| (target.clone(), until));
        }
    }

    /// How long Cloud still wants no attempt with `target`.
    pub(crate) fn blocked_for(&self, target: &Target) -> Option<Duration> {
        let (of, until) = self.blocked.as_ref()?;
        let left = until.saturating_duration_since(Instant::now());
        (of == target && !left.is_zero()).then_some(left)
    }

    /// Cloud has a message. True when this is the one that makes the connection stable.
    pub(crate) fn acknowledged(&mut self, latency: Duration) -> bool {
        let history = &mut self.history;
        history.publish_latency = latency;
        history.pubacks += 1;
        let is_stable = history.pubacks == STABLE_PUBACKS;
        if is_stable {
            history.last_connect_puback = epoch_seconds();
        }
        is_stable
    }

    /// `link` is what the watchers saw last, and becomes what they see now. True when a session ended.
    fn advance(&mut self, step: Step, now: i64, link: &mut Link) -> bool {
        let mut has_ended = false;
        match step {
            Step::Open { id, session } => {
                self.session = Some(session);
                self.session_id = id;
                self.history.connections += 1;
                self.history.last_connect = now;
                self.history.pubacks = 0;
                self.history.received = 0;
            }
            Step::Online { after_ping_timeout } => {
                self.reach(Stage::Online);
                self.reason = AclkStatus::CONNECTED;
                link.connection = self.history.connections;
                link.after_ping_timeout = after_ping_timeout;
            }
            Step::Close(reason) => {
                self.reach(Stage::Closing);
                self.reason = reason.unwrap_or(self.reason);
            }
            Step::End(reason) => {
                has_ended = self.session.take().is_some();
                self.reason = reason.unwrap_or(self.reason);
                if has_ended {
                    self.history.last_disconnect = now;
                }
            }
        }
        link.online = matches!(self.stage(), Some(Stage::Online | Stage::Closing));
        has_ended
    }

    fn reach(&mut self, stage: Stage) {
        if let Some(session) = &mut self.session {
            session.stage = stage;
        }
    }
}

impl Shared {
    /// Changes the state and what the watchers see, and logs it. Only for the task of the connection.
    pub(crate) fn advance(&self, step: Step) {
        let is_online = matches!(step, Step::Online { .. });
        let reason = match &step {
            Step::Open { .. } => None,
            Step::Online { .. } => Some(AclkStatus::CONNECTED),
            Step::Close(reason) | Step::End(reason) => *reason,
        };
        let mut link = *self.link.borrow();
        let (has_ended, session_id) = {
            let mut state = lock(&self.state);
            let has_ended = state.advance(step, epoch_seconds(), &mut link);
            (has_ended, state.session_id)
        };
        // not under the lock: who looks at the link may ask for the state meanwhile
        self.link.send_if_modified(|shown| {
            let is_news = *shown != link;
            *shown = link;
            is_news
        });

        if has_ended {
            tracing::warn!(
                source = "access",
                "ACLK DISCONNECTED (session {session_id})"
            );
        }
        if let Some(reason) = reason {
            let msg_id = nd_log::msgid::ACLK_CONNECTION;
            if is_online {
                tracing::info!(msg_id, "Netdata Cloud, ACLK connection status: {reason}");
            } else {
                tracing::error!(msg_id, "Netdata Cloud, ACLK connection status: {reason}");
            }
        }
        if is_online {
            tracing::info!(source = "access", "ACLK CONNECTED");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One connection, as the table at the top of the file has it.
    struct Life {
        state: State,
        link: Link,
        now: i64,
    }

    impl Life {
        fn new() -> Self {
            Self {
                state: State::new(),
                link: Link::default(),
                now: 0,
            }
        }

        /// The stage, whether others can send, whether the link is up, whether there are topics, the reason, and whether
        /// a session ended.
        fn take(&mut self, step: Step) -> (Option<Stage>, [bool; 3], Option<&'static str>, bool) {
            self.now += 1;
            let has_ended = self.state.advance(step, self.now, &mut self.link);
            let state = &self.state;
            let shown = [
                state.online(),
                self.link.online,
                state.topic(Topic::Command).is_some(),
            ];
            let reason = Some(state.reason().as_str());
            (state.stage(), shown, reason, has_ended)
        }

        fn open(&mut self, id: u64) -> (Option<Stage>, [bool; 3], Option<&'static str>, bool) {
            let topics = Topics::from([(Topic::Command, "/cmd".to_string())]);
            let session = Session::new(Target::of(Uuid::from_u128(1)), topics);
            self.take(Step::Open { id, session })
        }

        fn online(&mut self) -> (Option<Stage>, [bool; 3], Option<&'static str>, bool) {
            self.take(Step::Online {
                after_ping_timeout: false,
            })
        }
    }

    const NONE: [bool; 3] = [false, false, false];
    const OPENING: [bool; 3] = [false, false, true];
    const ONLINE: [bool; 3] = [true, true, true];
    const CLOSING: [bool; 3] = [false, true, true];

    #[test]
    fn every_way_through_a_session() {
        use AclkStatus as Why;
        let mut life = Life::new();
        // an attempt that fails
        let refused = life.take(Step::End(Some(Why::ENV_NOT_200)));
        assert_eq!(
            refused,
            (None, NONE, Some("/env response code is not 200"), false)
        );
        assert_eq!(life.state.history.last_disconnect, 0);

        let old = Some("/env response code is not 200");
        assert_eq!(life.open(70), (Some(Stage::Opening), OPENING, old, false));
        let connected = Some("connected");
        assert_eq!(
            life.online(),
            (Some(Stage::Online), ONLINE, connected, false)
        );
        assert_eq!((life.link.connection, life.state.session_id()), (1, 70));

        // with a goodbye
        let asked = Some("disconnected, due to remote request");
        let step = Step::Close(Some(Why::REMOTE_REQUEST));
        assert_eq!(
            life.take(step),
            (Some(Stage::Closing), CLOSING, asked, false)
        );
        assert_eq!(life.take(Step::End(None)), (None, NONE, asked, true));
        assert_eq!(life.state.history.last_disconnect, life.now);
        assert_eq!(life.state.session_id(), 70);

        // without one: the socket broke
        life.open(71);
        life.online();
        let lost = life.take(Step::End(Some(Why::OFFLINE)));
        assert_eq!(lost, (None, NONE, Some("offline"), true));

        // a panic, at each stage: the next session is as any other
        for stage in [Stage::Opening, Stage::Online, Stage::Closing] {
            life.open(72);
            if stage != Stage::Opening {
                life.online();
            }
            if stage == Stage::Closing {
                life.take(Step::Close(Some(Why::RELOAD)));
            }
            assert_eq!(life.state.stage(), Some(stage));
            let ended = life.take(Step::End(Some(Why::OFFLINE)));
            assert_eq!(ended, (None, NONE, Some("offline"), true), "{stage:?}");
            assert_eq!(life.open(73).1, OPENING, "{stage:?}");
            assert_eq!(life.online().1, ONLINE, "{stage:?}");
            life.take(Step::End(None));
        }
        // a panic between two sessions, or during an attempt
        let ended = life.take(Step::End(Some(Why::OFFLINE)));
        assert_eq!(ended, (None, NONE, Some("offline"), false));

        // the stop does not change what users are told
        life.open(74);
        life.online();
        let step = Step::Close(None);
        assert_eq!(
            life.take(step),
            (Some(Stage::Closing), CLOSING, connected, false)
        );
        assert_eq!(life.take(Step::End(None)), (None, NONE, connected, true));
    }

    #[test]
    fn watchers_hear_of_a_ping_timeout_with_the_next_session() {
        let mut life = Life::new();
        life.open(1);
        life.online();
        life.take(Step::Close(Some(AclkStatus::PING_TIMEOUT)));
        life.take(Step::End(None));
        life.open(2);
        assert!(!life.link.after_ping_timeout && life.link.connection == 1);
        life.take(Step::Online {
            after_ping_timeout: true,
        });
        assert!(life.link.after_ping_timeout && life.link.connection == 2);
    }

    #[test]
    fn a_ban_and_a_delay_outlive_the_session() {
        let (ours, other) = (Uuid::from_u128(1), Uuid::from_u128(2));
        let (ours, other) = (Target::of(ours), Target::of(other));
        let both = || Refusal {
            ban: true,
            retry_delay_s: Some(60),
        };
        let mut life = Life::new();
        life.state.claim_id = Some(ours.claim_id);
        life.open(1);
        life.online();
        life.state.obey(&ours, both());
        // a later word of Cloud without them takes neither back
        life.state.obey(&ours, Refusal::default());
        life.take(Step::Close(Some(AclkStatus::REMOTE_REQUEST)));
        life.take(Step::End(None));
        assert!(life.state.banned);
        // to look does not end it
        for _ in 0..2 {
            assert!(life.state.blocked_for(&ours) > Some(Duration::from_secs(50)));
        }
        assert_eq!(life.state.blocked_for(&other), None);
        life.open(2);
        life.online();
        assert!(life.state.banned && life.state.online());

        // the ban of a claim that is gone does not hit the one that is there now
        let mut life = Life::new();
        life.state.claim_id = Some(other.claim_id);
        life.state.obey(&ours, both());
        assert!(!life.state.banned);
        assert_eq!(life.state.blocked_for(&other), None);
    }

    #[test]
    fn the_third_acknowledgement_makes_a_session_stable() {
        let mut life = Life::new();
        for _ in 0..2 {
            life.open(1);
            let of_this = [1, 2, 3, 4].map(|ms| {
                let latency = Duration::from_millis(ms);
                life.state.acknowledged(latency)
            });
            assert_eq!(of_this, [false, false, true, false]);
        }
    }
}
