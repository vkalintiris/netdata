// SPDX-License-Identifier: GPL-3.0-or-later
//! `bearer_protection` and `bearer_get_token`: Cloud turns the protection on and asks for the tokens of its users.

use std::sync::Arc;

use nd_text::{JsonOptions, JsonWriter};
use uuid::Uuid;

use super::pretty;
use crate::bearer::BearerTokens;
use crate::cloud::Cloud;
use crate::host::Host;
use crate::params::uuid;
use crate::{ApiError, Call, Caller, Operation, Params, Reply};

/// For whom Cloud thinks the request is. Cloud routes by these, so a mismatch is an old route.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TokenRequest {
    pub claim_id: String,
    pub machine_guid: String,
    pub node_id: String,
}

impl TokenRequest {
    fn parse(params: &Params) -> Self {
        let text = |name| params.string(name).unwrap_or_default();
        Self {
            claim_id: text("claim_id"),
            machine_guid: text("machine_guid"),
            node_id: text("node_id"),
        }
    }

    fn claim_id(&self) -> Option<Uuid> {
        uuid(&self.claim_id)
    }

    fn is_for(&self, host: &Host) -> bool {
        self.machine_guid == host.machine_guid.to_string()
            && host
                .node_id
                .is_some_and(|id| self.node_id == id.to_string())
    }

    fn check(&self, cloud: &dyn Cloud, host: &Host) -> Result<(), ApiError> {
        if self
            .claim_id()
            .is_none_or(|id| cloud.claim_id() != Some(id))
        {
            let message = "The request is for a different claimed agent";
            return Err(ApiError::bad_request(message));
        }
        if !self.is_for(host) {
            let message = "The request is missing or not matching local UUIDs";
            return Err(ApiError::bad_request(message));
        }
        Ok(())
    }
}

pub struct BearerProtection {
    pub agent: Arc<Host>,
    pub cloud: Arc<dyn Cloud>,
    pub tokens: Arc<BearerTokens>,
}

impl Operation for BearerProtection {
    /// What to set, or `None` to ask.
    type Request = Option<bool>;

    fn parse(&self, call: &Call<'_>) -> Result<Option<bool>, ApiError> {
        TokenRequest::parse(&call.params).check(&*self.cloud, &self.agent)?;
        let is = |value: &str, names: &[&str]| names.iter().any(|n| n.eq_ignore_ascii_case(value));
        let mut protection = None;
        for value in call.params.all(&["bearer_protection"]) {
            protection = Some(if is(value, &["on", "true", "yes"]) {
                true
            } else if is(value, &["off", "false", "no"]) {
                false
            } else {
                return Err(ApiError::bad_request(
                    "Invalid bearer_protection value; use on/off, true/false or yes/no",
                ));
            });
        }
        Ok(protection)
    }

    fn run(&self, _: &Caller<'_>, protection: &Option<bool>) -> Result<Reply, ApiError> {
        if let Some(protected) = protection {
            self.tokens.set_protected(*protected);
        }
        let mut json = pretty();
        json.member_add_boolean("bearer_protection", self.tokens.is_protected());
        Ok(Reply::json(json.finalize()))
    }
}

/// Asks a child for a token of its own, by its function `bearer_get_token`.
pub trait ChildTokens: Send + Sync + 'static {
    fn get_token(&self, caller: &Caller<'_>, request: &TokenRequest) -> Result<Reply, ApiError>;
}

pub struct BearerGetToken {
    pub cloud: Arc<dyn Cloud>,
    pub tokens: Arc<BearerTokens>,
    pub children: Arc<dyn ChildTokens>,
}

impl BearerGetToken {
    /// The answer of the function `bearer_get_token` of this agent, which a parent calls for the user of `caller`.
    pub fn answer_parent(
        &self,
        caller: &Caller<'_>,
        request: &TokenRequest,
    ) -> Result<Reply, ApiError> {
        if !request
            .claim_id()
            .is_some_and(|id| self.cloud.is_claim_id_of_any(id))
        {
            return Err(ApiError::json(400, "The request is for a different agent"));
        }
        if !request.is_for(&caller.host) {
            let message = "The request is missing or not matching local node UUIDs";
            return Err(ApiError::json(400, message));
        }
        Ok(self.issue(caller))
    }

    fn issue(&self, caller: &Caller<'_>) -> Reply {
        let issued = self.tokens.issue(caller.auth);
        let mut json = JsonWriter::new(JsonOptions::MINIFY);
        json.member_add_int64("status", 200);
        json.member_add_string("mg", caller.host.machine_guid.to_string());
        json.member_add_boolean("bearer_protection", self.tokens.is_protected());
        json.member_add_uuid("token", Some(issued.token.as_bytes()));
        json.member_add_time_t("expiration", issued.expires);
        Reply::json(json.finalize())
    }
}

impl Operation for BearerGetToken {
    type Request = TokenRequest;

    fn parse(&self, call: &Call<'_>) -> Result<TokenRequest, ApiError> {
        Ok(TokenRequest::parse(&call.params))
    }

    fn run(&self, caller: &Caller<'_>, request: &TokenRequest) -> Result<Reply, ApiError> {
        request.check(&*self.cloud, &caller.host)?;
        if caller.host.local {
            Ok(self.issue(caller))
        } else {
            self.children.get_token(caller, request)
        }
    }
}
