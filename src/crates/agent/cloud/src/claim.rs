// SPDX-License-Identifier: GPL-3.0-or-later
//! Claiming: what [`Cloud`] offers for it, then the request (`claim-with-api.c`) and the places its settings come from
//! (`claim.c`, `claim_agent_automatically()`).
//!
//! Who changes the claim waits for its [`Turn`]. The connection is not touched: its task hears of the claim, and ends a
//! session that was made for another one.

use std::path::PathBuf;
use std::time::Duration;

use nd_base::lock;
use nd_tls::Chain;
use serde_json::{Value, json};
use uuid::Uuid;

use crate::conf::{self, CloudConf};
use crate::ini::{FILE_LIMIT, Ini};
use crate::link::Target;
use crate::status::CloudStatus;
use crate::{Cloud, Environment, keys};

const RESPONSE_LIMIT: usize = 10 * 1024 * 1024;
const ATTEMPTS: u32 = 5;
const TIMEOUT: Duration = Duration::from_secs(10);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);

/// Whoever has it may change the claim.
pub(crate) type Turn<'a> = tokio::sync::MutexGuard<'a, ()>;

impl Cloud {
    /// Claims the Agent with these settings, replacing any claim. The connection changes over at
    /// the next [`reload_claiming_state`](Self::reload_claiming_state).
    pub async fn claim(&self, request: &ClaimRequest) -> Result<Uuid, ClaimError> {
        let turn = self.0.claiming.lock().await;
        self.claim_in_turn(&turn, request).await
    }

    pub(crate) async fn claim_in_turn(
        &self,
        _turn: &Turn<'_>,
        request: &ClaimRequest,
    ) -> Result<Uuid, ClaimError> {
        let mut conf = lock(&self.0.conf).clone();
        let result = self.claimer().claim(request, &mut conf).await;
        match &result {
            Ok(_) => {
                self.0.apply_own_proxy(&mut conf);
                *lock(&self.0.conf) = conf;
                lock(&self.0.state).claim_failure = None;
            }
            Err(e) => lock(&self.0.state).claim_failure = Some(e.reason.clone()),
        }
        result
    }

    fn claimer(&self) -> Claimer {
        let c = &self.0.config;
        Claimer {
            cloud_dir: c.cloud_dir(),
            user_config_dir: c.user_config_dir.clone(),
            machine_guid: c.machine_guid.clone(),
            hostname: c.hostname.clone(),
            retry_delay: c.timing.claim_retry,
            env: c.env.clone(),
        }
    }

    /// Reads `cloud.conf` and the claim from `cloud.d`, or claims from `claim.conf`, the environment or
    /// `cloud.d/token`; lifts a ban. The connection is made again only if the claim, the URL, the
    /// proxy or `insecure` changed; a wait for the next attempt ends. True when claimed.
    pub async fn load_claiming_state(&self) -> bool {
        let turn = self.0.claiming.lock().await;
        self.load_in_turn(&turn).await
    }

    async fn load_in_turn(&self, _turn: &Turn<'_>) -> bool {
        let shared = &self.0;
        let dir = shared.config.cloud_dir();
        let current = {
            let mut state = lock(&shared.state);
            state.banned = false;
            state.claim_id
        };

        let mut conf = shared.load_conf();
        if conf.unreadable.is_some() {
            // the old values stay when they are those of this claim; the URL of another is not known
            let old = lock(&shared.conf).clone();
            if current.is_some() && conf::claimed_id(&old, &dir) == current {
                conf = old;
            }
        } else if conf.is_missing {
            if current.is_some() && conf::claimed_id(&conf, &dir) == current {
                conf = lock(&shared.conf).clone();
            } else {
                // as C: claims from before May 2020 have only the claimed_id file
                tracing::warn!(
                    "CLAIM: the Agent is claimed, but there is no '{}': it connects to the \
                     default address {}. If it belongs to another Netdata Cloud, claim it again.",
                    dir.join("cloud.conf").display(),
                    conf.url()
                );
            }
        }
        let mut claim_id = conf::claimed_id(&conf, &dir);
        let mut failure = lock(&shared.state)
            .claim_failure
            .take()
            .filter(|f| !f.starts_with(conf::UNREADABLE));
        if claim_id.is_none() {
            if let Some(reason) = &conf.unreadable {
                // claiming could send a token to the wrong Cloud
                failure = Some(reason.clone());
            } else if self
                .claimer()
                .claim_automatically(&mut conf, &mut failure)
                .await
            {
                claim_id = conf::claimed_id(&conf, &dir);
                shared.apply_own_proxy(&mut conf);
            }
        }
        lock(&shared.state).claim_failure = failure;
        *lock(&shared.conf) = conf;
        lock(&shared.state).claim_id = claim_id;
        shared.agent.claim_id_changed(claim_id);
        shared.control.send_modify(|c| {
            c.claim_id = claim_id;
            c.reloads += 1;
        });
        match claim_id {
            Some(_) => {
                tracing::info!("CLAIM: Found a valid claimed_id, setting state to AGENT_CLAIMED")
            }
            None => tracing::error!(
                "CLAIM: Unable to find our claimed_id, setting state to AGENT_UNCLAIMED"
            ),
        }
        claim_id.is_some()
    }

    /// `netdatacli reload-claiming-state`: loads the claim, waits a while to be online under it,
    /// and returns what to tell the user.
    pub async fn reload_claiming_state(&self) -> String {
        let turn = self.0.claiming.lock().await;
        self.reload_in_turn(turn).await
    }

    pub(crate) async fn reload_in_turn(&self, turn: Turn<'_>) -> String {
        tracing::info!("CLAIM: Reloading Agent Claiming configuration.");
        let claimed = self.load_in_turn(&turn).await;
        drop(turn);
        self.0.agent.claiming_reloaded();
        if claimed {
            // a session made with what was there before does not count
            let wanted = Target::current(&self.0, self.claim_id());
            let online = async {
                loop {
                    let is_current = wanted
                        .as_ref()
                        .is_some_and(|target| lock(&self.0.state).online_with(target));
                    if is_current && self.0.agent.local_node_id().is_some() {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
            };
            let _ = tokio::time::timeout(self.0.config.timing.reload_wait, online).await;
        } else {
            // so that what the user asks next does not show the old session
            let mut link = self.link();
            let offline = link.wait_for(|link| !link.online);
            let _ = tokio::time::timeout(self.0.config.timing.reload_wait, offline).await;
        }
        match self.status() {
            CloudStatus::Online => {
                "Netdata Agent is claimed to Netdata Cloud and is currently online.".into()
            }
            CloudStatus::Banned => {
                "Netdata Agent is claimed to Netdata Cloud, but it is banned.".into()
            }
            CloudStatus::Available => format!(
                "Netdata Agent is not claimed to Netdata Cloud: {}",
                self.claim_failure()
            ),
            CloudStatus::Offline => format!(
                "Netdata Agent is claimed to Netdata Cloud, but it is currently offline: {}",
                self.offline_reason()
            ),
            CloudStatus::Indirect => "Netdata Agent is not claimed to Netdata Cloud, but it is \
                                      currently online via parent."
                .into(),
        }
    }
}

/// The settings of one claim.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct ClaimRequest {
    pub url: String,
    pub token: String,
    /// Comma separated.
    pub rooms: String,
    /// Empty or `none` for no proxy, `env` for the environment's, else a proxy URL.
    pub proxy: String,
    pub insecure: bool,
}

// without the token and the proxy, and with no password in the URL
impl std::fmt::Debug for ClaimRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ClaimRequest")
            .field("url", &nd_mqtt::proxy::censor(&self.url))
            .field("rooms", &self.rooms)
            .field("insecure", &self.insecure)
            .finish_non_exhaustive()
    }
}

/// Why a claim failed: what users are told.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{reason}")]
pub struct ClaimError {
    pub reason: String,
    retry: bool,
}

fn fail(reason: impl Into<String>, retry: bool) -> ClaimError {
    ClaimError {
        reason: reason.into(),
        retry,
    }
}

pub(crate) struct Claimer {
    pub(crate) cloud_dir: PathBuf,
    pub(crate) user_config_dir: PathBuf,
    pub(crate) machine_guid: String,
    pub(crate) hostname: String,
    /// The pause after a failed attempt, which grows by a third of it each time.
    pub(crate) retry_delay: Duration,
    pub(crate) env: Environment,
}

impl Claimer {
    /// Claims with up to five attempts. On success the files of `cloud.d` are written and `conf`
    /// holds the new settings.
    pub(crate) async fn claim(
        &self,
        request: &ClaimRequest,
        conf: &mut CloudConf,
    ) -> Result<Uuid, ClaimError> {
        nd_files::create_private_dir(&self.cloud_dir, 0o777).map_err(|e| {
            fail(
                format!("cannot create '{}': {e}", self.cloud_dir.display()),
                false,
            )
        })?;
        let dir = self.cloud_dir.clone();
        tokio::task::spawn_blocking(move || keys::ensure_pair(&dir))
            .await
            .map_err(|_| fail("Cannot generate RSA key", false))?
            .map_err(|reason| fail(reason, false))?;

        let mut attempt = 0;
        loop {
            match self.send(request, conf).await {
                Ok(id) => return Ok(id),
                Err(e) => {
                    tracing::error!("CLAIM: {}", e.reason);
                    if !e.retry || attempt + 1 >= ATTEMPTS {
                        return Err(e);
                    }
                }
            }
            tokio::time::sleep(self.retry_delay + self.retry_delay * attempt / 3).await;
            attempt += 1;
        }
    }

    async fn send(&self, request: &ClaimRequest, conf: &mut CloudConf) -> Result<Uuid, ClaimError> {
        let claim_id = Uuid::new_v4();
        let public_path = self.cloud_dir.join("public.pem");
        let public_key = nd_files::read_text(&public_path, FILE_LIMIT).map_err(|_| {
            fail(
                format!("cannot read public key file '{}'", public_path.display()),
                false,
            )
        })?;
        // as C: the first that can be read, else the authorities of the system
        let trusted = ["trusted.pem", "cloud_fullchain.pem"]
            .into_iter()
            .map(|name| self.cloud_dir.join(name))
            .find_map(|path| match nd_files::read(&path, FILE_LIMIT) {
                Ok(pem) => Some((path, pem)),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
                Err(e) => {
                    tracing::warn!("CLAIM: cannot read '{}': {e}", path.display());
                    None
                }
            });

        let rooms: Vec<&str> = request
            .rooms
            .split(',')
            .map(str::trim)
            .filter(|r| !r.is_empty())
            .collect();
        let body = json!({
            "node": {"id": claim_id.to_string(), "hostname": self.hostname},
            "token": request.token,
            "rooms": rooms,
            "publicKey": public_key,
            "mGUID": self.machine_guid,
        });

        let describe = |what: String| {
            let trusted = trusted
                .as_ref()
                .map_or("none".into(), |(path, _)| path.display().to_string());
            format!(
                "{what}\nproxy: '{}',\ninsecure: {},\npublic key file: '{}',\ntrusted key file: '{trusted}'",
                nd_mqtt::proxy::censor(&request.proxy),
                request.insecure,
                public_path.display(),
            )
        };
        let configure = |e: &dyn std::fmt::Display| {
            fail(describe(format!("Cannot configure request: {e}")), false)
        };

        let mut client = reqwest::Client::builder()
            .timeout(TIMEOUT)
            .connect_timeout(CONNECT_TIMEOUT)
            .redirect(reqwest::redirect::Policy::none());
        let proxy = match request.proxy.as_str() {
            "" | "none" => None,
            "env" => environment_proxy(&request.url, &*self.env),
            url => Some((url.to_string(), None)),
        };
        match &proxy {
            None => client = client.no_proxy(),
            Some((url, bypass)) => {
                let url = proxy_url(url).map_err(|e| configure(&e))?;
                let proxy = reqwest::Proxy::all(url).map_err(|e| configure(&e))?;
                let bypass = bypass.as_deref().and_then(reqwest::NoProxy::from_string);
                client = client.proxy(proxy.no_proxy(bypass));
            }
        }
        if let Some((_, pem)) = &trusted {
            let certificates =
                reqwest::Certificate::from_pem_bundle(pem).map_err(|e| configure(&e))?;
            client = client.tls_certs_only(certificates);
        } else if !request.insecure {
            let config = tokio::task::spawn_blocking(tls_to_system)
                .await
                .map_err(|e| configure(&e))?
                .map_err(|e| configure(&e))?;
            client = client.tls_backend_preconfigured(config);
        }
        if request.insecure {
            client = client.tls_danger_accept_invalid_certs(true);
        }
        let client = client.build().map_err(|e| configure(&e))?;

        // libcurl takes an address without a scheme as http
        let scheme = if request.url.contains("://") {
            ""
        } else {
            "http://"
        };
        let slash = if request.url.ends_with('/') { "" } else { "/" };
        let url = format!(
            "{scheme}{}{slash}api/v1/spaces/nodes/{claim_id}",
            request.url
        );

        let secrets = [
            request.token.as_str(),
            password_of(&request.url),
            proxy.as_ref().map_or("", |(url, _)| password_of(url)),
        ];
        let failed = |e: reqwest::Error| {
            let e = e.without_url();
            let mut what = format!("{e}{}", causes(&e));
            for secret in secrets.iter().filter(|s| !s.is_empty()) {
                what = what.replace(secret, "XXX");
            }
            fail(describe(format!("Request failed with error: {what}")), true)
        };
        let mut response = client
            .put(url)
            .header("Content-Type", "application/json")
            .body(body.to_string())
            .send()
            .await
            .map_err(failed)?;
        let status = response.status().as_u16();
        let mut reply = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(failed)? {
            if reply.len() + chunk.len() > RESPONSE_LIMIT {
                return Err(fail(
                    describe(format!(
                        "Request failed: response body exceeded {RESPONSE_LIMIT} bytes"
                    )),
                    false,
                ));
            }
            reply.extend_from_slice(&chunk);
        }

        if status != 204 {
            return Err(refused(status, &reply));
        }

        let claim_text = claim_id.to_string();
        let mut new = conf.clone();
        new.unreadable = None;
        new.is_missing = false;
        for (name, value) in [
            ("url", request.url.as_str()),
            ("proxy", request.proxy.as_str()),
            ("token", request.token.as_str()),
            ("rooms", request.rooms.as_str()),
            ("insecure", if request.insecure { "yes" } else { "no" }),
            ("machine_guid", self.machine_guid.as_str()),
            ("claimed_id", claim_text.as_str()),
            ("hostname", self.hostname.as_str()),
        ] {
            new.set(name, value);
        }
        // first, as it has the URL: a claim id alone would not say to which Cloud it belongs
        new.save(&self.cloud_dir).map_err(|e| {
            tracing::error!("CLAIM: cannot save cloud.conf: {e}");
            fail("Failed to save claiming info to disk", false)
        })?;
        // for older Agents: cloud.conf has the claim id too, so nothing is lost without it
        if let Err(e) =
            conf::write_private(&self.cloud_dir.join("claimed_id"), claim_text.as_bytes())
        {
            tracing::error!("CLAIM: cannot save the claimed_id file: {e}");
        }
        *conf = new;
        Ok(claim_id)
    }

    /// `claim.conf`, then the environment, then `cloud.d/token`. True when one of them claimed the
    /// Agent; `failure` keeps the reason of the last one that tried and could not.
    pub(crate) async fn claim_automatically(
        &self,
        conf: &mut CloudConf,
        failure: &mut Option<String>,
    ) -> bool {
        for request in [self.read_claim_conf(), from_environment(conf, &*self.env)]
            .into_iter()
            .flatten()
        {
            if self.record(self.claim(&request, conf).await, failure) {
                return true;
            }
        }
        let token_path = self.cloud_dir.join("token");
        let rooms_path = self.cloud_dir.join("rooms");
        let read = |path: &PathBuf| {
            nd_files::read_users_text(path, FILE_LIMIT)
                .inspect_err(|e| {
                    if e.kind() != std::io::ErrorKind::NotFound {
                        tracing::error!("CLAIM: cannot read '{}': {e}", path.display());
                    }
                })
                .ok()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
        };
        let Some(token) = read(&token_path) else {
            return false;
        };
        let request = ClaimRequest {
            url: conf.url().to_string(),
            token,
            rooms: read(&rooms_path).unwrap_or_default(),
            proxy: conf.proxy().to_string(),
            insecure: conf.insecure(),
        };
        let claimed = self.record(self.claim(&request, conf).await, failure);
        if claimed {
            let _ = std::fs::remove_file(token_path);
            let _ = std::fs::remove_file(rooms_path);
        }
        claimed
    }

    fn record(&self, result: Result<Uuid, ClaimError>, failure: &mut Option<String>) -> bool {
        match result {
            Ok(_) => {
                *failure = None;
                true
            }
            Err(e) => {
                *failure = Some(e.reason);
                false
            }
        }
    }

    fn read_claim_conf(&self) -> Option<ClaimRequest> {
        let path = self.user_config_dir.join("claim.conf");
        let ini = Ini::load(&path)
            .map_err(|e| tracing::error!("CLAIM: cannot load '{}': {e}", path.display()))
            .ok()??;
        let get = |name, default: &str| ini.get("global", name).unwrap_or(default).to_string();
        let request = ClaimRequest {
            url: get("url", conf::DEFAULT_URL),
            token: get("token", ""),
            rooms: get("rooms", ""),
            proxy: get("proxy", "env"),
            insecure: nd_text::option::boolean(&get("insecure", "no")),
        };
        (!request.url.is_empty() && !request.token.is_empty()).then_some(request)
    }
}

/// The TLS of a `reqwest` client that trusts what every other TLS client of the daemon does.
pub fn tls_to_system() -> Result<rustls::ClientConfig, rustls::Error> {
    let trusted = Chain::to_system(&nd_tls::system_roots());
    Ok(nd_tls::client(trusted)?.with_no_client_auth())
}

/// The proxy the environment names for `url` as libcurl picks it (`HTTP_PROXY` is also taken), and
/// the hosts that bypass it.
fn environment_proxy(
    url: &str,
    env: &(dyn Fn(&str) -> Option<String> + Send + Sync),
) -> Option<(String, Option<String>)> {
    let first = |names: &[&str]| names.iter().find_map(|n| env(n).filter(|v| !v.is_empty()));
    let https = url
        .split_once("://")
        .is_some_and(|(scheme, _)| scheme.eq_ignore_ascii_case("https"));
    let own = if https {
        ["https_proxy", "HTTPS_PROXY"]
    } else {
        ["http_proxy", "HTTP_PROXY"]
    };
    let proxy = first(&own).or_else(|| first(&["all_proxy", "ALL_PROXY"]))?;
    Some((proxy, first(&["no_proxy", "NO_PROXY"])))
}

/// A proxy setting as libcurl reads it, for `reqwest`. Checked here, because `reqwest` ignores a
/// proxy it does not understand and would send the token directly.
fn proxy_url(proxy: &str) -> Result<String, String> {
    let (scheme, rest) = proxy.split_once("://").unwrap_or(("http", proxy));
    let scheme = match scheme.to_ascii_lowercase().as_str() {
        "socks" => "socks4".to_string(),
        known @ ("http" | "https" | "socks4" | "socks4a" | "socks5" | "socks5h") => {
            known.to_string()
        }
        unknown if unknown.bytes().all(|b| b.is_ascii_alphanumeric()) => {
            return Err(format!("unsupported proxy scheme '{unknown}'"));
        }
        _ => return Err("unsupported proxy scheme".into()),
    };
    let host = authority(rest).rsplit('@').next().unwrap_or_default();
    let plain = |b: u8| b.is_ascii_alphanumeric() || b"-._:[]".contains(&b);
    if host.is_empty() || !host.bytes().all(plain) {
        return Err("invalid proxy address".into());
    }
    Ok(format!("{scheme}://{rest}"))
}

fn authority(rest: &str) -> &str {
    rest.split(['/', '?', '#']).next().unwrap_or_default()
}

/// The password in a URL, or nothing.
fn password_of(url: &str) -> &str {
    let rest = url.split_once("://").map_or(url, |(_, rest)| rest);
    authority(rest)
        .rsplit_once('@')
        .and_then(|(user, _)| user.split_once(':'))
        .map_or("", |(_, password)| password)
}

/// What is behind an error: `reqwest` alone says only that sending failed.
fn causes(error: &dyn std::error::Error) -> String {
    let mut out = String::new();
    let mut next = error.source();
    while let Some(cause) = next {
        let text = cause.to_string();
        if !out.contains(&text) {
            out.push_str(": ");
            out.push_str(&text);
        }
        next = cause.source();
    }
    out
}

fn from_environment(
    conf: &CloudConf,
    env: &(dyn Fn(&str) -> Option<String> + Send + Sync),
) -> Option<ClaimRequest> {
    let set = |name| env(name).filter(|v| !v.is_empty());
    let token = set("NETDATA_CLAIM_TOKEN")?;
    let url = set("NETDATA_CLAIM_URL").unwrap_or_else(|| conf.url().to_string());
    let insecure = env("NETDATA_EXTRA_CLAIM_OPTS")
        .is_some_and(|opts| opts.split_ascii_whitespace().any(|o| o == "-insecure"));
    Some(ClaimRequest {
        url,
        token,
        rooms: env("NETDATA_CLAIM_ROOMS").unwrap_or_default(),
        proxy: set("NETDATA_CLAIM_PROXY").unwrap_or_else(|| "env".into()),
        insecure,
    })
    .filter(|r| !r.url.is_empty())
}

/// The reason for every status but success.
fn refused(status: u16, body: &[u8]) -> ClaimError {
    match status {
        422 if body.is_empty() => fail(
            format!("Failed with an empty response, code {status}"),
            false,
        ),
        422 => {
            let json: Option<Value> = serde_json::from_slice(body).ok();
            let key = json
                .as_ref()
                .and_then(|j| j.get("errorMsgKey"))
                .and_then(Value::as_str);
            let reason = match key {
                Some("ErrInvalidNodeID") => "Failed: the node id is invalid".into(),
                Some("ErrInvalidNodeName") => "Failed: the node name is invalid".into(),
                Some("ErrInvalidRoomID") => "Failed: one or more room ids are invalid".into(),
                Some("ErrInvalidPublicKey") => "Failed: the public key is invalid".into(),
                Some(key) => format!("Failed with description '{key}'"),
                None => format!("Failed with a response code {status}"),
            };
            fail(reason, false)
        }
        102 => fail("Claiming is in progress", false),
        403 => fail("Failed: token is expired, not found, or invalid", false),
        409 => fail("Failed: agent is already claimed", false),
        500 => fail("Failed: received Internal Server Error", true),
        503 => fail("Failed: Netdata Cloud is unavailable", true),
        504 => fail("Failed: Gateway Timeout", true),
        _ => fail(format!("Failed with response code {status}"), true),
    }
}
