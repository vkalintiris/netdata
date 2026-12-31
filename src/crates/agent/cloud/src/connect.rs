// SPDX-License-Identifier: GPL-3.0-or-later
//! One attempt to connect, in three steps: what Cloud says of itself (`/env`), the login with the key of the claim (OTP),
//! and MQTT. Each returns what the next one needs, and changes nothing that others see.

use nd_base::lock;
use nd_cloud_proto::{AgentConnectionUpdate, Topic};
use nd_mqtt::https::{self, Method, Request};
use nd_mqtt::proxy::Proxy;
use nd_mqtt::url::Url;
use nd_mqtt::{ConnectParams, Connection, Will, tls};
use uuid::Uuid;
use zeroize::Zeroize;

use crate::Shared;
use crate::auth::{self, Env, Password, Refusal};
use crate::keys::PrivateKey;
use crate::link::{Attempts, Target};
use crate::state::Session;
use crate::status::AclkStatus;

/// Why there is no connection, and what Cloud dictated with it.
pub(crate) struct Failure {
    pub(crate) reason: AclkStatus,
    pub(crate) refusal: Refusal,
}

impl From<AclkStatus> for Failure {
    fn from(reason: AclkStatus) -> Self {
        Self {
            reason,
            refusal: Refusal::default(),
        }
    }
}

impl Failure {
    /// Cloud answered with an error.
    fn refused(reason: AclkStatus, body: &[u8]) -> Self {
        Self {
            reason,
            refusal: auth::parse_refusal(body),
        }
    }
}

/// Connected, but nothing was said yet.
pub(crate) struct Connected {
    pub(crate) connection: Connection,
    /// Microseconds since the epoch.
    pub(crate) session_id: u64,
    pub(crate) session: Session,
}

/// How to reach Cloud in this attempt.
struct Route<'a> {
    shared: &'a Shared,
    claim_id: Uuid,
    proxy: Option<&'a Proxy>,
    tls: &'a tls::Config,
    /// Learned at the first server that has no working IPv6.
    ipv4_only: &'a mut bool,
}

impl Route<'_> {
    async fn fetch(
        &mut self,
        method: Method,
        url: &Url,
        path: &str,
        body: &[u8],
    ) -> Result<https::Response, Failure> {
        let request = Request {
            method,
            host: &url.host,
            port: url.port.unwrap_or(443),
            path,
            body,
            timeout: self.shared.config.timing.https,
            proxy: self.proxy,
            tls: self.tls,
        };
        https::request(&request, self.ipv4_only).await.map_err(|e| {
            tracing::error!("ACLK: HTTPS request to {} failed: {e}", url.host);
            AclkStatus::from(&e).into()
        })
    }
}

pub(crate) async fn connect(
    shared: &Shared,
    attempts: &mut Attempts,
    target: Target,
    base: &Url,
    key: &PrivateKey,
) -> Result<Connected, Failure> {
    tracing::debug!("ACLK: attempting to connect now");
    attempts.params = None;
    lock(&shared.state).history.base_url = Some(target.url.clone());

    let verification = match target.insecure {
        true => tls::Verification::AllowSelfSigned,
        false => tls::Verification::Full,
    };
    let tls = tls::Config::new(verification, shared.config.tls_roots.clone()).map_err(|e| {
        tracing::error!("ACLK: cannot set up TLS: {e}");
        AclkStatus("cannot create SSL ctx")
    })?;
    let selected = shared.proxy();
    let mut route = Route {
        shared,
        claim_id: target.claim_id,
        proxy: selected.proxy.as_ref(),
        tls: &tls,
        ipv4_only: &mut attempts.ipv4_only,
    };

    let env = environment(&mut route, base).await?;
    let password = log_in(&mut route, &env, key).await;
    // also when the login failed; but an attempt that is given up meanwhile leaves the defaults
    attempts.params = Some(env.backoff);
    let password = password?;
    let (connection, session_id) = open(&mut route, &env, &password).await?;
    Ok(Connected {
        connection,
        session_id,
        session: Session::new(target, password.topics),
    })
}

/// Where to log in, where MQTT is, and how long to wait between attempts.
async fn environment(route: &mut Route<'_>, base: &Url) -> Result<Env, Failure> {
    let version = route.shared.config.agent_version.as_str();
    let path = format!(
        "/api/v1/env?v={}&cap=proto,ctx&claim_id={}",
        version.strip_prefix('v').unwrap_or(version),
        route.claim_id
    );
    let reply = route.fetch(Method::Get, base, &path, b"").await?;
    if reply.status != 200 {
        tracing::error!("ACLK: ENV response code is not 200 (got {})", reply.status);
        return Err(Failure::refused(AclkStatus::ENV_NOT_200, &reply.body));
    }
    if reply.body.is_empty() {
        return Err(AclkStatus::ENV_EMPTY.into());
    }
    auth::parse_env(&reply.body).map_err(|e| {
        tracing::error!("ACLK: failed to get ACLK environment: {e}");
        AclkStatus::ENV_INVALID.into()
    })
}

/// Proves that the key of the claim is here, for the password and the topics of one session.
async fn log_in(route: &mut Route<'_>, env: &Env, key: &PrivateKey) -> Result<Password, Failure> {
    if !env.proto_encoding {
        return Err(AclkStatus::OLD_PROTOCOL.into());
    }
    if !env
        .capabilities
        .iter()
        .any(|c| c.eq_ignore_ascii_case("proto"))
    {
        return Err(AclkStatus::NO_PROTOCOL_CAPABILITY.into());
    }
    let claim_id = route.claim_id;
    let url = Url::parse(&env.auth_endpoint).map_err(|_| AclkStatus::INVALID_AUTH_URL)?;
    let node = format!("{}/node/{claim_id}", url.path.trim_end_matches('/'));

    let path = format!("{node}/challenge");
    let reply = route.fetch(Method::Get, &url, &path, b"").await?;
    if reply.status != 200 {
        let status = reply.status;
        tracing::error!("ACLK: OTP Challenge HTTP code not 200 (got {status})");
        return Err(Failure::refused(AclkStatus::CHALLENGE_NOT_200, &reply.body));
    }
    let challenge = auth::parse_challenge(&reply.body).ok_or(AclkStatus::CHALLENGE_INVALID)?;
    let response = key.decrypt(&challenge).map_err(|e| {
        tracing::error!("ACLK: Couldn't decrypt the challenge received: {e}");
        AclkStatus::CHALLENGE_DECRYPTION
    })?;

    let body = serde_json::json!({
        "agent_version": route.shared.config.agent_version,
        "response": base64::Engine::encode(&base64::engine::general_purpose::STANDARD, response),
    })
    .to_string();
    let path = format!("{node}/password");
    let mut reply = route
        .fetch(Method::Post, &url, &path, body.as_bytes())
        .await?;
    if reply.status != 201 {
        let status = reply.status;
        tracing::error!("ACLK: OTP Password HTTP code not 201 (got {status})");
        return Err(Failure::refused(AclkStatus::PASSWORD_NOT_201, &reply.body));
    }
    if reply.body.is_empty() {
        return Err(AclkStatus::PASSWORD_EMPTY.into());
    }
    let password = auth::parse_password(&reply.body, claim_id);
    reply.body.zeroize();
    password.map_err(|e| {
        tracing::error!("ACLK: Error parsing response of password endpoint: {e}");
        AclkStatus::PASSWORD_INVALID.into()
    })
}

/// The MQTT connection, and the id of the session. The last will names it: so Cloud learns of a connection that breaks.
async fn open(
    route: &mut Route<'_>,
    env: &Env,
    password: &Password,
) -> Result<(Connection, u64), Failure> {
    let will_topic = password
        .topics
        .get(&Topic::AgentConnection)
        .ok_or(AclkStatus::NO_WILL_TOPIC)?;
    let endpoint = env
        .mqtt5_endpoint
        .as_deref()
        .ok_or(AclkStatus::NO_TRANSPORT)?;
    let url = Url::parse(endpoint).map_err(|_| AclkStatus::INVALID_TRANSPORT_URL)?;

    let session_id = nd_base::now_us();
    let claim_id = route.claim_id.to_string();
    let will = AgentConnectionUpdate {
        claim_id: claim_id.as_bytes(),
        reachable: false,
        session_id: session_id as i64,
        lwt: true,
        updated_at: nd_base::now_us().into(),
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
        proxy: route.proxy,
        ..ConnectParams::new(
            &url.host,
            url.port.unwrap_or(443),
            &password.client_id,
            route.tls,
        )
    };
    let connection = route.shared.client.connect(&params, route.ipv4_only).await;
    let connection = connection.map_err(|e| {
        tracing::error!("ACLK: connection attempt failed: {e}");
        AclkStatus::from(&e)
    })?;
    Ok((connection, session_id))
}
