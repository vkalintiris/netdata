// SPDX-License-Identifier: GPL-3.0-or-later
//! The claim request (`claim-with-api.c`) and the places claiming settings come from
//! (`claim.c`, `claim_agent_automatically()`).

use std::error::Error as _;
use std::path::PathBuf;
use std::time::Duration;

use serde_json::{Value, json};
use uuid::Uuid;

use crate::conf::{self, CloudConf};
use crate::ini::Ini;
use crate::keys;

const RESPONSE_LIMIT: usize = 10 * 1024 * 1024;
const ATTEMPTS: u32 = 5;
const TIMEOUT: Duration = Duration::from_secs(10);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);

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

impl std::fmt::Debug for ClaimRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ClaimRequest")
            .field("url", &self.url)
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
    pub cloud_dir: PathBuf,
    pub user_config_dir: PathBuf,
    pub machine_guid: String,
    pub hostname: String,
    /// The pause after a failed attempt, which grows by a third of it each time.
    pub retry_delay: Duration,
}

impl Claimer {
    /// Claims with up to five attempts. On success the files of `cloud.d` are written and `conf`
    /// holds the new settings.
    pub(crate) async fn claim(
        &self,
        request: &ClaimRequest,
        conf: &mut CloudConf,
    ) -> Result<Uuid, ClaimError> {
        std::fs::create_dir_all(&self.cloud_dir).map_err(|e| {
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
        let public_key = std::fs::read_to_string(&public_path).map_err(|_| {
            fail(
                format!("cannot read public key file '{}'", public_path.display()),
                false,
            )
        })?;
        let trusted = ["trusted.pem", "cloud_fullchain.pem"]
            .into_iter()
            .map(|name| self.cloud_dir.join(name))
            .find(|path| path.exists());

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
                .map_or("none".into(), |p| p.display().to_string());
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
        match request.proxy.as_str() {
            "env" => {}
            "" | "none" => client = client.no_proxy(),
            url => {
                client = client.proxy(reqwest::Proxy::all(url).map_err(|e| configure(&e))?);
            }
        }
        if let Some(path) = &trusted {
            let pem = std::fs::read(path).map_err(|e| configure(&e))?;
            let certificates =
                reqwest::Certificate::from_pem_bundle(&pem).map_err(|e| configure(&e))?;
            client = client.tls_certs_only(certificates);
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

        let failed = |e: reqwest::Error| {
            let cause = e.source().map(|s| format!(": {s}")).unwrap_or_default();
            let what = format!("Request failed with error: {}{cause}", e.without_url());
            fail(describe(what), true)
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

        // older Agents read the claim id from its own file
        let claim_text = claim_id.to_string();
        let mut new = conf.clone();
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
        let saved = conf::write_private(&self.cloud_dir.join("claimed_id"), claim_text.as_bytes())
            .map_err(|e| tracing::error!("CLAIM: cannot save the claimed_id file: {e}"))
            .is_ok();
        new.save(&self.cloud_dir).map_err(|e| {
            tracing::error!("CLAIM: cannot save cloud.conf (claimed_id saved: {saved}): {e}");
            fail("Failed to save claiming info to disk", false)
        })?;
        *conf = new;
        Ok(claim_id)
    }

    /// `claim.conf`, then the environment, then `cloud.d/token`. True when one of them claimed the
    /// Agent; `failure` keeps the reason of the last one that tried and could not.
    pub(crate) async fn claim_automatically(
        &self,
        conf: &mut CloudConf,
        env: &(dyn Fn(&str) -> Option<String> + Send + Sync),
        failure: &mut Option<String>,
    ) -> bool {
        for request in [self.read_claim_conf(), from_environment(conf, env)]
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
            std::fs::read_to_string(path)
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
            insecure: conf::boolean(&get("insecure", "no")),
        };
        (!request.url.is_empty() && !request.token.is_empty()).then_some(request)
    }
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
