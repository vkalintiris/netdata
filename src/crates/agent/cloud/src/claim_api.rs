// SPDX-License-Identifier: GPL-3.0-or-later
//! `/api/v2/claim` and `/api/v3/claim` (`api_v2_claim.c`): claiming from the dashboard, by
//! someone who can read a key file on the server.

use std::path::PathBuf;

use nd_base::lock;
use nd_text::JsonWriter;
use uuid::Uuid;

use crate::Cloud;
use crate::claim::ClaimRequest;
use crate::conf::write_private;
use crate::status::CloudStatus;

/// The query parameters.
#[derive(Clone, Default)]
pub struct ClaimApiRequest<'a> {
    pub key: Option<&'a str>,
    pub token: Option<&'a str>,
    pub rooms: Option<&'a str>,
    pub url: Option<&'a str>,
}

// without the key and the token
impl std::fmt::Debug for ClaimApiRequest<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ClaimApiRequest")
            .field("url", &self.url.map(nd_mqtt::proxy::censor))
            .field("rooms", &self.rooms)
            .finish_non_exhaustive()
    }
}

/// What to answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClaimApiReply {
    /// Version 2 refuses in plain text, with HTTP 400.
    Refused(&'static str),
    /// A JSON answer: [`Cloud::write_claim_api`] writes its members.
    Json {
        http_code: u16,
        /// Absent when nothing was asked for.
        success: Option<bool>,
        message: String,
    },
}

/// The UUID in `netdata_random_session_id`.
pub(crate) struct SessionKey {
    path: PathBuf,
    key: Option<Uuid>,
}

impl SessionKey {
    pub(crate) fn new(path: PathBuf) -> Self {
        let mut this = Self { path, key: None };
        this.rotate();
        this
    }

    fn rotate(&mut self) {
        let key = Uuid::new_v4();
        self.key = write_private(&self.path, format!("{key}\n").as_bytes())
            .map_err(|e| {
                tracing::error!(
                    "Cannot write the random session id file '{}': {e}",
                    self.path.display()
                );
            })
            .ok()
            .map(|()| key);
    }

    /// Writes the file again when it could not be written before.
    fn ensure(&mut self) {
        if self.key.is_none() {
            self.rotate();
        }
    }

    fn matches(&self, guid: &str) -> bool {
        self.key.is_some() && nd_text::uuid::parse(guid).map(Uuid::from_bytes) == self.key
    }
}

fn valid_parameter(value: &str) -> bool {
    value
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b".,-:/_".contains(&b))
}

impl Cloud {
    fn can_be_claimed(&self) -> bool {
        matches!(
            self.status(),
            CloudStatus::Available | CloudStatus::Offline | CloudStatus::Indirect
        )
    }

    /// Handles the claim API of `version` 2 or 3.
    pub async fn claim_api(&self, version: u8, request: ClaimApiRequest<'_>) -> ClaimApiReply {
        let info = ClaimApiReply::Json {
            http_code: 200,
            success: None,
            message: String::new(),
        };
        let Some(key) = request.key.filter(|_| self.can_be_claimed()) else {
            // the answer names the key file: it has to be there
            lock(&self.0.session_key).ensure();
            return info;
        };
        let refuse = |message: &'static str| match version {
            0..3 => ClaimApiReply::Refused(message),
            _ => ClaimApiReply::Json {
                http_code: 400,
                success: Some(false),
                message: message.into(),
            },
        };
        let parameters = {
            let mut session = lock(&self.0.session_key);
            // a wrong key leaves it: else anyone could keep the owner from claiming
            if !session.matches(key) {
                return refuse("invalid key");
            }
            // the claim of the start can take a minute, and this thread is one of the web server
            let Ok(turn) = self.0.claiming.try_lock() else {
                return ClaimApiReply::Json {
                    http_code: 200,
                    success: Some(false),
                    message: "Claiming is already in progress, try again in a minute".into(),
                };
            };
            session.rotate();
            match (request.token, request.url) {
                (Some(token), Some(url))
                    if [token, url, request.rooms.unwrap_or_default()]
                        .into_iter()
                        .all(valid_parameter) =>
                {
                    Some((turn, token, url))
                }
                _ => None,
            }
        };
        let Some((turn, token, url)) = parameters else {
            return refuse("invalid parameters");
        };
        let claim = {
            let conf = lock(&self.0.conf);
            ClaimRequest {
                url: url.into(),
                token: token.into(),
                rooms: request.rooms.unwrap_or_default().into(),
                proxy: conf.proxy().into(),
                insecure: conf.insecure(),
            }
        };
        let (success, message) = match self.claim_in_turn(&turn, &claim).await {
            Ok(_) => {
                self.reload_in_turn(turn).await;
                (true, "ok".to_string())
            }
            Err(e) => (false, e.reason),
        };
        ClaimApiReply::Json {
            http_code: 200,
            success: Some(success),
            message,
        }
    }

    /// Writes the members of the JSON answer, up to `agents`, which the caller adds.
    /// `docker` says the Agent runs in a container.
    pub fn write_claim_api(
        &self,
        wb: &mut JsonWriter,
        success: Option<bool>,
        message: &str,
        docker: bool,
        now: i64,
    ) {
        if let Some(success) = success {
            wb.member_add_boolean("success", success);
            wb.member_add_string("message", message);
        }
        self.write_cloud_status(wb, now);
        if success == Some(true) {
            return;
        }
        wb.member_add_boolean("can_be_claimed", self.can_be_claimed());
        let path = lock(&self.0.session_key).path.display().to_string();
        let command = if docker {
            "docker exec netdata cat"
        } else {
            "sudo cat"
        };
        let quote = if path.contains(' ') { "\"" } else { "" };
        wb.member_add_string("key_filename", &path);
        wb.member_add_string("cmd", format!("{command} {quote}{path}{quote}"));
        wb.member_add_string(
            "help",
            "We need to verify this server is yours. SSH to this server and run this command. \
             It will give you a UUID. Copy and paste this UUID to this box:",
        );
    }
}
