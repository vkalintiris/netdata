// SPDX-License-Identifier: GPL-3.0-or-later
//! The task of the connection: wait for a claim, back off, connect, serve the session, and again (`aclk.c`). What it goes
//! through is in `state.rs`, an attempt in `connect.rs`.

use std::pin::pin;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use nd_cloud_proto::{
    AgentConnectionUpdate, CancelPendingRequest, ContextsCheckpoint, CreateNodeInstanceResult,
    DisconnectReq, RxMessage, SendAlarmCheckpoint, SendAlarmConfiguration, SendAlarmSnapshot,
    StartAlarmStreaming, StopStreamingContexts, Topic, TxMessage,
};
use nd_mqtt::url::Url;
use nd_mqtt::{Backoff, Connection, Event};
use tokio::sync::watch;
use uuid::Uuid;

use crate::auth::{BackoffParams, Refusal};
use crate::connect::{Connected, connect};
use crate::keys::PrivateKey;
use crate::messages::Inbound;
use crate::query::{self, Replier};
use crate::state::Step;
use crate::status::AclkStatus;
use crate::{Control, Shared, capas, epoch_seconds, epoch_us, lock};

const GOODBYE_ACK: Duration = Duration::from_secs(2);
const GOODBYE_FLUSH: Duration = Duration::from_secs(4);

/// What survives between attempts.
#[derive(Default)]
pub(crate) struct Attempts {
    backoff: Backoff,
    /// From the last `/env` reply.
    pub(crate) params: Option<BackoffParams>,
    pub(crate) ipv4_only: bool,
    /// The last session ended with one.
    after_ping_timeout: bool,
}

/// What a connection is made with. A reload that leaves it alone does not disturb the connection.
// no `Debug`: the proxy has a password
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct Target {
    pub(crate) claim_id: Uuid,
    pub(crate) url: String,
    proxy: String,
    pub(crate) insecure: bool,
}

impl Target {
    pub(crate) fn current(shared: &Shared, claim_id: Option<Uuid>) -> Option<Self> {
        let conf = lock(&shared.conf);
        Some(Self {
            claim_id: claim_id?,
            url: conf.url().to_string(),
            proxy: conf.proxy().to_string(),
            insecure: conf.insecure(),
        })
    }

    #[cfg(test)]
    pub(crate) fn of(claim_id: Uuid) -> Self {
        Self {
            claim_id,
            url: String::new(),
            proxy: String::new(),
            insecure: false,
        }
    }

    /// The connection made with this has to end.
    fn is_over(&self, shared: &Shared, control: &Control) -> bool {
        control.stop || Self::current(shared, control.claim_id).as_ref() != Some(self)
    }
}

/// Why a session is being ended on purpose.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Goodbye {
    Requested,
    PingTimeout,
    Reload,
    Stop,
}

impl Goodbye {
    /// The stop leaves the reason as it is.
    fn reason(self) -> Option<AclkStatus> {
        match self {
            Self::Requested => Some(AclkStatus::REMOTE_REQUEST),
            Self::PingTimeout => Some(AclkStatus::PING_TIMEOUT),
            Self::Reload => Some(AclkStatus::RELOAD),
            Self::Stop => None,
        }
    }
}

pub(crate) async fn run(shared: &Arc<Shared>) {
    let mut control = shared.control.subscribe();
    let mut attempts = Attempts::default();
    // those the last attempt or session knew of
    let mut reloads = control.borrow().reloads;
    let mut key_error = None;
    loop {
        let Control { stop, claim_id, .. } = *control.borrow_and_update();
        if stop {
            shared.queries.cancel_all();
            return;
        }
        if lock(&shared.conf).unreadable.is_some() {
            // it is looked at again and again, but told once
            if lock(&shared.state).reason() != AclkStatus::UNREADABLE_CONF {
                shared.advance(Step::End(Some(AclkStatus::UNREADABLE_CONF)));
            }
            wait(&mut control, shared.config.timing.claim_poll).await;
            continue;
        }
        let Some((claim_id, key)) = ready(shared, claim_id, &mut key_error) else {
            wait(&mut control, shared.config.timing.claim_poll).await;
            continue;
        };
        let Some(target) = Target::current(shared, Some(claim_id)) else {
            continue;
        };

        let delay = reconnect_delay(shared, &target, &mut attempts);
        {
            let mut state = lock(&shared.state);
            state.history.next_attempt = epoch_seconds() + delay.as_secs() as i64;
            state.history.last_backoff = delay;
        }
        tracing::debug!(
            "Wait before attempting to reconnect in {:.3} seconds",
            delay.as_secs_f64()
        );
        // a new claim or URL does not wait for the old one's turn; nor does a reload, but a delay that Cloud asked for is
        // still there after it
        let woken = control.wait_for(|c| target.is_over(shared, c) || c.reloads != reloads);
        if tokio::time::timeout(delay, woken).await.is_ok() {
            attempts.backoff.reset();
            reloads = control.borrow().reloads;
            continue;
        }
        reloads = control.borrow_and_update().reloads;

        let Ok(base) = Url::parse(&target.url) else {
            shared.advance(Step::End(Some(AclkStatus::INVALID_CLOUD_URL)));
            tracing::error!("ACLK: base URL '{}' cannot be parsed.", target.url);
            wait(&mut control, shared.config.timing.bad_url).await;
            continue;
        };

        let connected = tokio::select! {
            connected = connect(shared, &mut attempts, target.clone(), &base, &key) => connected,
            _ = control.wait_for(|c| target.is_over(shared, c)) => {
                attempts.backoff.reset();
                continue;
            }
        };
        match connected {
            Ok(connected) => {
                // one bad IPv6 attempt does not rule it out for ever
                attempts.ipv4_only = false;
                serve(shared, connected, &target, &mut attempts, &mut control).await;
                reloads = control.borrow().reloads;
            }
            Err(failure) => {
                lock(&shared.state).obey(&target, failure.refusal);
                shared.advance(Step::End(Some(failure.reason)));
            }
        }
    }
}

async fn wait(control: &mut watch::Receiver<Control>, limit: Duration) {
    let _ = tokio::time::timeout(limit, control.changed()).await;
}

/// Claimed, and the key of the claim can be read. `logged` is the last failure told, which is not
/// told again.
fn ready(
    shared: &Shared,
    claim_id: Option<Uuid>,
    logged: &mut Option<String>,
) -> Option<(Uuid, PrivateKey)> {
    let claim_id = claim_id?;
    match PrivateKey::load(&shared.config.cloud_dir()) {
        Ok(key) => {
            *logged = None;
            Some((claim_id, key))
        }
        Err(e) => {
            let e = e.to_string();
            if logged.as_ref() != Some(&e) {
                tracing::error!(
                    "ACLK: Claimed agent cannot establish ACLK - unable to load private key: {e}"
                );
                *logged = Some(e);
            }
            None
        }
    }
}

fn reconnect_delay(shared: &Shared, target: &Target, attempts: &mut Attempts) -> Duration {
    let state = lock(&shared.state);
    if state.banned {
        attempts.backoff.reset();
        // a reload lifts the ban, so it may end this wait
        return shared.config.timing.banned_retry;
    }
    if let Some(left) = state.blocked_for(target) {
        attempts.backoff.reset();
        return left;
    }
    let p = attempts.params.unwrap_or_default();
    attempts.backoff.next_delay(p.base, p.min_s, p.max_s)
}

async fn serve(
    shared: &Arc<Shared>,
    connected: Connected,
    target: &Target,
    attempts: &mut Attempts,
    control: &mut watch::Receiver<Control>,
) {
    let Connected {
        mut connection,
        session_id: id,
        session,
    } = connected;
    session.subscribe(&shared.client);
    shared.advance(Step::Open { id, session });
    send_connection_update(shared, target.claim_id, true);
    shared.advance(Step::Online {
        after_ping_timeout: std::mem::take(&mut attempts.after_ping_timeout),
    });

    // one future for the whole session: it looks at the settings when a claim or a reload is through, and not at each
    // event, which could find them half changed, or only written for later
    let mut over = pin!(control.wait_for(|c| target.is_over(shared, c)));
    let goodbye = loop {
        let event = tokio::select! {
            event = connection.next_event() => event,
            changed = &mut over => {
                break match changed.map(|c| c.stop) {
                    Ok(false) => Goodbye::Reload,
                    _ => Goodbye::Stop,
                };
            }
        };
        match event {
            Ok(Event::Message { topic, payload, .. }) => {
                if let Some(goodbye) = on_message(shared, target, &topic, &payload) {
                    break goodbye;
                }
            }
            Ok(Event::PubAck { latency, .. }) => {
                shared.agent.message_acked(latency);
                if lock(&shared.state).acknowledged(latency) {
                    attempts.backoff.reset();
                }
            }
            Ok(Event::SubAck { latency } | Event::PingResp { latency }) => {
                shared.agent.message_acked(latency);
            }
            Ok(Event::PingTimeout) => break Goodbye::PingTimeout,
            Ok(Event::ServerDisconnect { reason }) => {
                tracing::error!("ACLK: the server disconnected with reason code {reason}");
            }
            Err(e) => {
                // without a DISCONNECT: Cloud refuses a new login while it sees the old one
                tracing::error!("Connection Error or Dropped: {e}");
                drop(connection);
                shared.advance(Step::End(Some(AclkStatus(e.status()))));
                return;
            }
        }
    };

    attempts.after_ping_timeout = goodbye == Goodbye::PingTimeout;
    if goodbye == Goodbye::Reload {
        attempts.backoff.reset();
    }
    if goodbye == Goodbye::Stop {
        shared.queries.cancel_all();
    }
    shared.advance(Step::Close(goodbye.reason()));
    say_goodbye(shared, connection, target).await;
    shared.advance(Step::End(None));
}

/// The packet id, when it was queued.
fn send_connection_update(shared: &Shared, claim_id: Uuid, reachable: bool) -> Option<u16> {
    let claim_text = claim_id.to_string();
    let capabilities = capas::agent(&shared.agent.capabilities());
    let (topic, session_id) = {
        let state = lock(&shared.state);
        let topic = state.topic(Topic::AgentConnection)?.to_string();
        (topic, state.session_id())
    };
    let message = AgentConnectionUpdate {
        claim_id: claim_text.as_bytes(),
        reachable,
        session_id: session_id as i64,
        lwt: false,
        updated_at: epoch_us().into(),
        capabilities: &capabilities,
    }
    .encode();
    shared.log_message(
        "OUTGOING",
        &topic,
        TxMessage::UpdateAgentConnection.name(),
        &message,
    );
    shared
        .client
        .publish(&topic, message)
        .map_err(|e| tracing::error!("ACLK: cannot send the connection update: {e}"))
        .ok()
}

/// Tells Cloud we are going, under the claim of this session even after a reclaim; waits for it
/// to acknowledge, and closes. Of what Cloud says meanwhile, only when to come back counts.
async fn say_goodbye(shared: &Shared, mut connection: Connection, target: &Target) {
    if let Some(id) = send_connection_update(shared, target.claim_id, false) {
        let acknowledged = async {
            loop {
                match connection.next_event().await {
                    Ok(Event::PubAck { packet_id, .. }) if packet_id == id => break,
                    Ok(Event::Message { topic, payload, .. })
                        if RxMessage::from_name(message_name(&topic))
                            == Some(RxMessage::DisconnectReq) =>
                    {
                        on_disconnect_request(shared, target, &payload);
                    }
                    Ok(_) => {}
                    Err(_) => break,
                }
            }
        };
        if tokio::time::timeout(GOODBYE_ACK, acknowledged)
            .await
            .is_err()
        {
            tracing::error!("ACLK: Wasn't able to gracefully shutdown ACLK in time!");
        }
    }
    connection.disconnect(GOODBYE_FLUSH).await;
}

fn message_name(topic: &str) -> &str {
    topic.rsplit('/').next().unwrap_or_default()
}

/// False when it cannot be read.
fn on_disconnect_request(shared: &Shared, target: &Target, payload: &[u8]) -> bool {
    let Ok(request) = DisconnectReq::decode(payload) else {
        return false;
    };
    if request.permaban {
        tracing::error!("Cloud Banned This Agent!");
    }
    tracing::info!(
        "Cloud requested disconnect (EC={}, \"{}\"), reconnect after {} seconds",
        request.error_code,
        request.error_description,
        request.reconnect_after_seconds
    );
    let refusal = Refusal {
        ban: request.permaban,
        retry_delay_s: Some(request.reconnect_after_seconds).filter(|s| *s > 0),
    };
    lock(&shared.state).obey(target, refusal);
    true
}

fn on_message(
    shared: &Arc<Shared>,
    target: &Target,
    topic: &str,
    payload: &[u8],
) -> Option<Goodbye> {
    lock(&shared.state).history.received += 1;
    let name = message_name(topic);
    let Some(message) = RxMessage::from_name(name) else {
        tracing::error!("Do not know how to handle message of type '{name}'. Ignoring");
        return None;
    };
    if message.is_obsolete() {
        tracing::error!("Received obsolete {name} msg");
        return None;
    }
    shared.log_message("INCOMING", topic, name, payload);

    let bad = || tracing::error!("Error processing message of type '{name}'");
    macro_rules! decode {
        ($type:ty) => {
            match <$type>::decode(payload) {
                Ok(m) => m,
                Err(_) => {
                    bad();
                    return None;
                }
            }
        };
    }
    let inbound = match message {
        RxMessage::Cmd => {
            match query::parse_command(payload) {
                Ok(command) => {
                    let replier: Arc<dyn Replier> = shared.clone();
                    shared.queries.submit(command, replier);
                }
                Err(e) => tracing::error!("ACLK: invalid cmd message: {e}"),
            }
            return None;
        }
        RxMessage::DisconnectReq => {
            if !on_disconnect_request(shared, target, payload) {
                bad();
                return None;
            }
            return Some(Goodbye::Requested);
        }
        RxMessage::CancelPendingRequest => {
            let request = decode!(CancelPendingRequest);
            tracing::info!(
                source = "access",
                priority = "notice",
                "ACLK CancelPendingRequest REQ: {}, cloud trace-id: {}",
                request.request_id,
                request.trace_id
            );
            if !shared.queries.cancel(&request.request_id) {
                tracing::error!(
                    "CancelPending Request for {} failed. No such pending request.",
                    request.request_id
                );
            }
            return None;
        }
        RxMessage::CreateNodeInstanceResult => {
            let m = decode!(CreateNodeInstanceResult);
            Inbound::CreateNodeInstanceResult(m)
        }
        RxMessage::SendNodeInstances => Inbound::SendNodeInstances,
        RxMessage::StartAlarmStreaming => {
            Inbound::StartAlarmStreaming(decode!(StartAlarmStreaming))
        }
        RxMessage::SendAlarmCheckpoint => {
            Inbound::SendAlarmCheckpoint(decode!(SendAlarmCheckpoint))
        }
        RxMessage::SendAlarmSnapshot => {
            let m = decode!(SendAlarmSnapshot);
            Inbound::SendAlarmCheckpoint(SendAlarmCheckpoint {
                node_id: m.node_id,
                claim_id: m.claim_id,
                version: 0,
            })
        }
        RxMessage::SendAlarmConfiguration => {
            Inbound::SendAlarmConfiguration(decode!(SendAlarmConfiguration))
        }
        RxMessage::ContextsCheckpoint => {
            let m = decode!(ContextsCheckpoint);
            shared.context_based.store(true, Ordering::Relaxed);
            Inbound::ContextsCheckpoint(m)
        }
        RxMessage::StopStreamingContexts => {
            if !shared.context_based.load(Ordering::Relaxed) {
                tracing::error!(
                    "Received StopStreamingContexts message but context based communication was \
                     not enabled. Ignoring message"
                );
                return None;
            }
            Inbound::StopStreamingContexts(decode!(StopStreamingContexts))
        }
        // handled above
        RxMessage::StreamChartsAndDimensions
        | RxMessage::ChartsAndDimensionsAck
        | RxMessage::UpdateChartConfigs => return None,
    };
    shared.deliver(inbound, payload.len());
    None
}
