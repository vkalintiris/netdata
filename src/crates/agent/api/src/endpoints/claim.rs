// SPDX-License-Identifier: GPL-3.0-or-later
//! `/api/v2/claim` and `/api/v3/claim`: claiming the agent from its dashboard. The endpoint is open to everyone, so
//! whoever claims must show the key in a file that only an administrator of the server can read.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use nd_http::route::ApiVersion;
use uuid::Uuid;

use super::{agent_member, pretty};
use crate::cloud::{Claim, Cloud};
use crate::host::Host;
use crate::{ApiError, Call, Caller, Operation, Reply, files};

/// The parameters. Without a key it only asks for the state.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ClaimRequest {
    pub key: Option<String>,
    pub token: Option<String>,
    pub rooms: Option<String>,
    pub url: Option<String>,
}

pub struct ClaimEndpoint {
    agent: Arc<Host>,
    cloud: Arc<dyn Cloud>,
    /// The agent runs in a container, which the command shown to the user must enter.
    docker: bool,
    path: PathBuf,
    key: Mutex<Option<Uuid>>,
}

/// These go to Cloud and to `claim.conf`.
fn harmless(value: &str) -> bool {
    value
        .bytes()
        .all(|c| c.is_ascii_alphanumeric() || b".,-:/_".contains(&c))
}

impl ClaimRequest {
    fn claim(&self) -> Option<Claim<'_>> {
        let claim = Claim {
            url: self.url.as_deref()?,
            token: self.token.as_deref()?,
            rooms: self.rooms.as_deref().unwrap_or_default(),
        };
        [claim.url, claim.token, claim.rooms]
            .into_iter()
            .all(harmless)
            .then_some(claim)
    }
}

impl ClaimEndpoint {
    /// Writes a new key to `<varlib>/netdata_random_session_id`.
    pub fn new(varlib: &Path, agent: Arc<Host>, cloud: Arc<dyn Cloud>, docker: bool) -> Self {
        let this = Self {
            agent,
            cloud,
            docker,
            path: varlib.join("netdata_random_session_id"),
            key: Mutex::new(None),
        };
        this.with_key(|key| *key = this.new_key());
        this
    }

    fn with_key<T>(&self, work: impl FnOnce(&mut Option<Uuid>) -> T) -> T {
        work(&mut self.key.lock().unwrap_or_else(PoisonError::into_inner))
    }

    /// `None` when it cannot be written: then nobody could know it.
    fn new_key(&self) -> Option<Uuid> {
        let key = Uuid::new_v4();
        match files::write(&self.path, format!("{key}\n").as_bytes(), 0o640) {
            Ok(()) => Some(key),
            Err(e) => {
                tracing::error!(
                    "cannot write the claiming key to {}: {e}",
                    self.path.display()
                );
                None
            }
        }
    }

    /// Takes the key when it is right, and makes a new one: each works once. A wrong key changes nothing, or anyone
    /// could keep the owner from claiming.
    fn take_key(&self, given: &str) -> bool {
        self.with_key(|key| {
            let right = key.is_some() && Uuid::try_parse(given).ok() == *key;
            if right {
                *key = self.new_key();
            }
            right
        })
    }

    fn answer(&self, caller: &Caller<'_>, outcome: Option<(bool, &str)>) -> Reply {
        let mut json = pretty();
        if let Some((success, message)) = outcome {
            json.member_add_boolean("success", success);
            json.member_add_string("message", message);
        }
        self.cloud.write_status(&mut json, caller.now);
        if !outcome.is_some_and(|(success, _)| success) {
            json.member_add_boolean("can_be_claimed", self.cloud.can_be_claimed());
            // after a failure to write there is no file to show
            let has_key = self.with_key(|key| {
                *key = key.take().or_else(|| self.new_key());
                key.is_some()
            });
            if has_key {
                let path = self.path.display().to_string();
                let command = if self.docker {
                    "docker exec netdata cat"
                } else {
                    "sudo cat"
                };
                let quote = if path.contains(' ') { "\"" } else { "" };
                json.member_add_string("key_filename", &path);
                json.member_add_string("cmd", format!("{command} {quote}{path}{quote}"));
                json.member_add_string(
                    "help",
                    "We need to verify this server is yours. SSH to this server and run this command. \
                     It will give you a UUID. Copy and paste this UUID to this box:",
                );
            }
        }
        agent_member(&mut json, &self.agent, caller.now);
        Reply::json(json.finalize())
    }
}

impl Operation for ClaimEndpoint {
    type Request = ClaimRequest;

    fn parse(&self, call: &Call<'_>) -> Result<ClaimRequest, ApiError> {
        let p = &call.params;
        Ok(ClaimRequest {
            key: p.string("key"),
            token: p.string("token"),
            rooms: p.string("rooms"),
            url: p.string("url"),
        })
    }

    fn run(&self, caller: &Caller<'_>, request: &ClaimRequest) -> Result<Reply, ApiError> {
        let Some(key) = request
            .key
            .as_deref()
            .filter(|_| self.cloud.can_be_claimed())
        else {
            return Ok(self.answer(caller, None));
        };
        let refused = if !self.take_key(key) {
            "invalid key"
        } else if let Some(claim) = request.claim() {
            return Ok(match self.cloud.claim(&claim) {
                Ok(()) => self.answer(caller, Some((true, "ok"))),
                Err(why) => self.answer(caller, Some((false, &why))),
            });
        } else {
            "invalid parameters"
        };
        if caller.version == ApiVersion::V3 {
            Ok(self.answer(caller, Some((false, refused))).code(400))
        } else {
            Err(ApiError::bad_request(refused))
        }
    }
}
