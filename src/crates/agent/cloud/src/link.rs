// SPDX-License-Identifier: GPL-3.0-or-later
//! The connection: wait for a claim, back off, `/env`, the OTP exchange, the MQTT session, and
//! again (`aclk.c`).

use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use nd_cloud_proto::{
    AgentConnectionUpdate, CancelPendingRequest, ContextsCheckpoint, CreateNodeInstanceResult,
    DisconnectReq, RxMessage, SendAlarmCheckpoint, SendAlarmConfiguration, SendAlarmSnapshot,
    StartAlarmStreaming, StopStreamingContexts, Topic, TxMessage,
};
use nd_mqtt::https::{self, Method, Request};
use nd_mqtt::url::Url;
use nd_mqtt::{Backoff, ConnectError, ConnectParams, Connection, Event, Will, tls};
use tokio::sync::watch;
use tokio::time::Instant;
use uuid::Uuid;
use zeroize::Zeroize;

use crate::auth::{self, BackoffParams, Refusal, Topics};
use crate::keys::PrivateKey;
use crate::messages::Inbound;
use crate::query::{self, Replier};
use crate::status::AclkStatus;
use crate::{Control, Shared, capas, epoch_seconds, epoch_us, lock};

/// How many acknowledged publishes make a connection stable.
const STABLE_PUBACKS: u64 = 3;
const GOODBYE_ACK: Duration = Duration::from_secs(2);
const GOODBYE_FLUSH: Duration = Duration::from_secs(4);

/// What survives between attempts.
#[derive(Default)]
struct Attempts {
    backoff: Backoff,
    /// From the last `/env` reply.
    params: Option<BackoffParams>,
    ipv4_only: bool,
    after_ping_timeout: bool,
}

/// What a connection is made with. A reload that leaves it alone does not disturb the connection.
// no `Debug`: the proxy has a password
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct Target {
    claim_id: Uuid,
    url: String,
    proxy: String,
    insecure: bool,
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
            if lock(&shared.state).status != AclkStatus::UNREADABLE_CONF {
                shared.set_status(AclkStatus::UNREADABLE_CONF);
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

        let (delay, told_by_cloud) = reconnect_delay(shared, &mut attempts);
        {
            let mut state = lock(&shared.state);
            state.next_attempt = epoch_seconds() + delay.as_secs() as i64;
            state.last_backoff = delay;
        }
        tracing::debug!(
            "Wait before attempting to reconnect in {:.3} seconds",
            delay.as_secs_f64()
        );
        // a new claim or URL does not wait for the old one's turn; nor does a reload, unless Cloud
        // asked for the delay
        let woken = control
            .wait_for(|c| target.is_over(shared, c) || !told_by_cloud && c.reloads != reloads);
        if tokio::time::timeout(delay, woken).await.is_ok() {
            attempts.backoff.reset();
            reloads = control.borrow().reloads;
            continue;
        }
        reloads = control.borrow_and_update().reloads;

        let Ok(base) = Url::parse(&target.url) else {
            shared.set_status(AclkStatus::INVALID_CLOUD_URL);
            tracing::error!("ACLK: base URL '{}' cannot be parsed.", target.url);
            wait(&mut control, shared.config.timing.bad_url).await;
            continue;
        };

        let connected = tokio::select! {
            connected = connect(shared, &mut attempts, &target, &base, &key) => connected,
            _ = control.wait_for(|c| target.is_over(shared, c)) => {
                attempts.backoff.reset();
                continue;
            }
        };
        match connected {
            Ok((connection, topics, session_id)) => {
                // one bad IPv6 attempt does not rule it out for ever
                attempts.ipv4_only = false;
                serve(
                    shared,
                    connection,
                    topics,
                    session_id,
                    target,
                    &mut attempts,
                    &mut control,
                )
                .await;
                reloads = control.borrow().reloads;
            }
            Err(status) => shared.set_status(status),
        }
    }
}

/// The session that a panic dropped is over, without a word to Cloud.
pub(crate) fn after_panic(shared: &Shared) {
    let session = {
        let state = lock(&shared.state);
        (!state.topics.is_empty()).then_some(state.session_id)
    };
    if let Some(session_id) = session {
        on_disconnect(shared, session_id);
    }
    shared.set_status(AclkStatus::OFFLINE);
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

/// The delay, and whether Cloud asked for it.
fn reconnect_delay(shared: &Shared, attempts: &mut Attempts) -> (Duration, bool) {
    let mut state = lock(&shared.state);
    if state.banned {
        attempts.backoff.reset();
        // a reload lifts the ban, so it may end this wait
        return (shared.config.timing.banned_retry, false);
    }
    if let Some(until) = state.block_until.take() {
        let left = until.saturating_duration_since(Instant::now());
        if !left.is_zero() {
            attempts.backoff.reset();
            return (left, true);
        }
    }
    let p = attempts.params.unwrap_or_default();
    let delay = attempts.backoff.next_delay(p.base, p.min_s, p.max_s);
    (delay, false)
}

fn apply(shared: &Shared, refusal: Refusal) {
    let mut state = lock(&shared.state);
    state.banned |= refusal.ban;
    if let Some(seconds) = refusal.retry_delay_s {
        state.block_until = Instant::now().checked_add(Duration::from_secs(seconds));
    }
}

async fn connect(
    shared: &Arc<Shared>,
    attempts: &mut Attempts,
    target: &Target,
    base: &Url,
    key: &PrivateKey,
) -> Result<(Connection, Topics, u64), AclkStatus> {
    let claim_id = target.claim_id;
    tracing::debug!("ACLK: attempting to connect now");
    attempts.params = None;
    lock(&shared.state).base_url = Some(target.url.clone());

    let verification = match target.insecure {
        true => tls::Verification::AllowSelfSigned,
        false => tls::Verification::Full,
    };
    let tls_config =
        tls::Config::new(verification, shared.config.tls_roots.clone()).map_err(|e| {
            tracing::error!("ACLK: cannot set up TLS: {e}");
            AclkStatus("cannot create SSL ctx")
        })?;
    let selected = shared.proxy();
    let proxy = selected.proxy.as_ref();

    let mut fetch = async |method, url: &Url, path: &str, body: &[u8]| {
        let request = Request {
            method,
            host: &url.host,
            port: url.port.unwrap_or(443),
            path,
            body,
            timeout: shared.config.timing.https,
            proxy,
            tls: &tls_config,
        };
        https::request(&request, &mut attempts.ipv4_only)
            .await
            .map_err(|e| {
                tracing::error!("ACLK: HTTPS request to {} failed: {e}", url.host);
                AclkStatus::from(&e)
            })
    };

    // /env
    let version = shared.config.agent_version.as_str();
    let path = format!(
        "/api/v1/env?v={}&cap=proto,ctx&claim_id={claim_id}",
        version.strip_prefix('v').unwrap_or(version)
    );
    let reply = fetch(Method::Get, base, &path, b"").await?;
    if reply.status != 200 {
        tracing::error!("ACLK: ENV response code is not 200 (got {})", reply.status);
        apply(shared, auth::parse_refusal(&reply.body));
        return Err(AclkStatus::ENV_NOT_200);
    }
    if reply.body.is_empty() {
        return Err(AclkStatus::ENV_EMPTY);
    }
    let env = auth::parse_env(&reply.body).map_err(|e| {
        tracing::error!("ACLK: failed to get ACLK environment: {e}");
        AclkStatus::ENV_INVALID
    })?;
    // `fetch` borrows `attempts`, so the parameters are stored once it is done
    let result = async {
        if !env.proto_encoding {
            return Err(AclkStatus::OLD_PROTOCOL);
        }
        if !env.capabilities.iter().any(|c| c.eq_ignore_ascii_case("proto")) {
            return Err(AclkStatus::NO_PROTOCOL_CAPABILITY);
        }

        let auth_url =
            Url::parse(&env.auth_endpoint).map_err(|_| AclkStatus::INVALID_AUTH_URL)?;
        let node = format!("{}/node/{claim_id}", auth_url.path.trim_end_matches('/'));

        let reply = fetch(Method::Get, &auth_url, &format!("{node}/challenge"), b"").await?;
        if reply.status != 200 {
            tracing::error!("ACLK: OTP Challenge HTTP code not 200 (got {})", reply.status);
            apply(shared, auth::parse_refusal(&reply.body));
            return Err(AclkStatus::CHALLENGE_NOT_200);
        }
        let challenge =
            auth::parse_challenge(&reply.body).ok_or(AclkStatus::CHALLENGE_INVALID)?;
        let response = key.decrypt(&challenge).map_err(|e| {
            tracing::error!("ACLK: Couldn't decrypt the challenge received: {e}");
            AclkStatus::CHALLENGE_DECRYPTION
        })?;
        let body = serde_json::json!({
            "agent_version": version,
            "response": base64::Engine::encode(&base64::engine::general_purpose::STANDARD, response),
        })
        .to_string();
        let path = format!("{node}/password");
        let mut reply = fetch(Method::Post, &auth_url, &path, body.as_bytes()).await?;
        if reply.status != 201 {
            tracing::error!("ACLK: OTP Password HTTP code not 201 (got {})", reply.status);
            apply(shared, auth::parse_refusal(&reply.body));
            return Err(AclkStatus::PASSWORD_NOT_201);
        }
        if reply.body.is_empty() {
            return Err(AclkStatus::PASSWORD_EMPTY);
        }
        let password = auth::parse_password(&reply.body, claim_id);
        reply.body.zeroize();
        password.map_err(|e| {
            tracing::error!("ACLK: Error parsing response of password endpoint: {e}");
            AclkStatus::PASSWORD_INVALID
        })
    }
    .await;
    attempts.params = Some(env.backoff);
    let password = result?;

    let will_topic = password
        .topics
        .get(&Topic::AgentConnection)
        .ok_or(AclkStatus::NO_WILL_TOPIC)?;
    let endpoint = env
        .mqtt5_endpoint
        .as_deref()
        .ok_or(AclkStatus::NO_TRANSPORT)?;
    let mqtt = Url::parse(endpoint).map_err(|_| AclkStatus::INVALID_TRANSPORT_URL)?;

    let session_id = epoch_us();
    lock(&shared.state).session_id = session_id;
    let claim_text = claim_id.to_string();
    let will = AgentConnectionUpdate {
        claim_id: claim_text.as_bytes(),
        reachable: false,
        session_id: session_id as i64,
        lwt: true,
        updated_at: epoch_us().into(),
        capabilities: &[],
    }
    .encode();

    let params = ConnectParams {
        username: Some(&password.username),
        password: Some(&password.password),
        will: Some(Will {
            topic: will_topic,
            payload: &will,
        }),
        proxy,
        ..ConnectParams::new(
            &mqtt.host,
            mqtt.port.unwrap_or(443),
            &password.client_id,
            &tls_config,
        )
    };
    let connection = shared
        .client
        .connect(&params, &mut attempts.ipv4_only)
        .await
        .map_err(|e| {
            tracing::error!("ACLK: connection attempt failed: {e}");
            AclkStatus(match e {
                ConnectError::Session(e) => e.status(),
                ConnectError::Proxy(_) => "proxy negotiation failed",
                ConnectError::Socket(nd_mqtt::net::SocketError::ConnectionRefused) => {
                    "connection refused"
                }
                ConnectError::Socket(nd_mqtt::net::SocketError::CannotResolveHostname) => {
                    "cannot resolve hostname"
                }
                ConnectError::Socket(nd_mqtt::net::SocketError::Timeout) => "timeout",
                ConnectError::InvalidParameters(_) => "disconnected, socket error",
            })
        })?;
    Ok((connection, password.topics, session_id))
}

async fn serve(
    shared: &Arc<Shared>,
    mut connection: Connection,
    topics: Topics,
    session_id: u64,
    target: Target,
    attempts: &mut Attempts,
    control: &mut watch::Receiver<Control>,
) {
    let claim_id = target.claim_id;
    lock(&shared.state).target = Some(target.clone());
    on_connect(shared, topics, claim_id, attempts.after_ping_timeout);
    attempts.after_ping_timeout = false;

    let goodbye = loop {
        let event = tokio::select! {
            event = connection.next_event() => event,
            changed = control.wait_for(|c| target.is_over(shared, c)) => {
                break match changed.map(|c| c.stop) {
                    Ok(false) => Goodbye::Reload,
                    _ => Goodbye::Stop,
                };
            }
        };
        match event {
            Ok(Event::Message { topic, payload, .. }) => {
                if let Some(goodbye) = on_message(shared, &topic, &payload) {
                    break goodbye;
                }
            }
            Ok(Event::PubAck { latency, .. }) => {
                shared.agent.message_acked(latency);
                let stable = {
                    let mut state = lock(&shared.state);
                    state.publish_latency = latency;
                    state.pubacks += 1;
                    let stable = state.pubacks == STABLE_PUBACKS;
                    if stable {
                        state.last_connect_puback = epoch_seconds();
                    }
                    stable
                };
                if stable {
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
                on_disconnect(shared, session_id);
                shared.set_status(AclkStatus(e.status()));
                return;
            }
        }
    };

    let status = match goodbye {
        Goodbye::Requested => Some(AclkStatus::REMOTE_REQUEST),
        Goodbye::PingTimeout => Some(AclkStatus::PING_TIMEOUT),
        Goodbye::Reload => Some(AclkStatus::RELOAD),
        Goodbye::Stop => None,
    };
    if let Some(status) = status {
        shared.set_status(status);
    }
    attempts.after_ping_timeout = goodbye == Goodbye::PingTimeout;
    if goodbye == Goodbye::Reload {
        attempts.backoff.reset();
    }
    if goodbye == Goodbye::Stop {
        shared.queries.cancel_all();
    }
    say_goodbye(shared, connection, claim_id).await;
    on_disconnect(shared, session_id);
}

fn on_connect(shared: &Arc<Shared>, topics: Topics, claim_id: Uuid, after_ping_timeout: bool) {
    for topic in [Topic::Command, Topic::CommandV1] {
        if let Some(path) = topics.get(&topic)
            && let Err(e) = shared.client.subscribe(path)
        {
            tracing::error!("ACLK: cannot subscribe to {path}: {e}");
        }
    }
    for path in topics.values() {
        shared.client.set_topic_alias(path);
    }

    {
        let mut state = lock(&shared.state);
        state.topics = topics;
        state.pubacks = 0;
        state.received = 0;
        state.connections += 1;
        state.last_connect = epoch_seconds();
    }
    send_connection_update(shared, claim_id, true);

    let connection = {
        let mut state = lock(&shared.state);
        state.online = true;
        state.connections
    };
    shared.set_status(AclkStatus::CONNECTED);
    tracing::info!(source = "access", "ACLK CONNECTED");
    shared.link.send_modify(|link| {
        link.online = true;
        link.connection = connection;
        link.after_ping_timeout = after_ping_timeout;
    });
}

fn on_disconnect(shared: &Shared, session_id: u64) {
    {
        let mut state = lock(&shared.state);
        state.online = false;
        state.topics.clear();
        state.last_disconnect = epoch_seconds();
    }
    tracing::warn!(
        source = "access",
        "ACLK DISCONNECTED (session {session_id})"
    );
    shared.link.send_modify(|link| link.online = false);
}

/// The packet id, when it was queued.
fn send_connection_update(shared: &Shared, claim_id: Uuid, reachable: bool) -> Option<u16> {
    let claim_text = claim_id.to_string();
    let capabilities = capas::agent(&shared.agent.capabilities());
    let (topic, session_id) = {
        let state = lock(&shared.state);
        let topic = state.topics.get(&Topic::AgentConnection)?.clone();
        (topic, state.session_id)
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
/// to acknowledge, and closes.
async fn say_goodbye(shared: &Shared, mut connection: Connection, claim_id: Uuid) {
    lock(&shared.state).online = false;
    if let Some(id) = send_connection_update(shared, claim_id, false) {
        let acknowledged = async {
            loop {
                match connection.next_event().await {
                    Ok(Event::PubAck { packet_id, .. }) if packet_id == id => break,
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

fn on_message(shared: &Arc<Shared>, topic: &str, payload: &[u8]) -> Option<Goodbye> {
    lock(&shared.state).received += 1;
    let name = topic.rsplit('/').next().unwrap_or_default();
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
            let request = decode!(DisconnectReq);
            if request.permaban {
                tracing::error!("Cloud Banned This Agent!");
            }
            tracing::info!(
                "Cloud requested disconnect (EC={}, \"{}\"), reconnect after {} seconds",
                request.error_code,
                request.error_description,
                request.reconnect_after_seconds
            );
            apply(
                shared,
                Refusal {
                    ban: request.permaban,
                    retry_delay_s: Some(request.reconnect_after_seconds).filter(|s| *s > 0),
                },
            );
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
