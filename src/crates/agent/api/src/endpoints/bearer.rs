// SPDX-License-Identifier: GPL-3.0-or-later
//! `bearer_protection` and `bearer_get_token`: Cloud turns the protection on and asks for the tokens of its users.

use std::sync::Arc;

use nd_functions::{Access, Definition, HostFunctions, Origin, Reply as FunctionReply, local};
use nd_http::{Auth, AuthMethod, Role};
use nd_text::{JsonOptions, JsonWriter};
use serde_json::Value;
use uuid::Uuid;

use super::{FunctionCalls, pretty};
use crate::bearer::BearerTokens;
use crate::cloud::Cloud;
use crate::host::{Host, Hosts};
use crate::params::uuid;
use crate::{ApiError, Call, Caller, Operation, Params, Reply, access};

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
    /// The request must name the agent. Its node id changes with a claim, so it is asked for at each call.
    pub agents: Arc<dyn Hosts>,
    pub cloud: Arc<dyn Cloud>,
    pub tokens: Arc<BearerTokens>,
}

impl Operation for BearerProtection {
    /// What to set, or `None` to ask.
    type Request = Option<bool>;

    fn parse(&self, call: &Call<'_>) -> Result<Option<bool>, ApiError> {
        TokenRequest::parse(&call.params).check(&*self.cloud, &self.agents.localhost())?;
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

/// The function by which a parent asks a child. Hidden, so only the agent itself calls it.
const GET_TOKEN: &str = "bearer_get_token";
const GET_TOKEN_TIMEOUT: i32 = 10;

/// Asks a child for a token of its own, by its function `bearer_get_token`.
pub trait ChildTokens: Send + Sync + 'static {
    fn get_token(&self, caller: &Caller<'_>, request: &TokenRequest) -> Result<Reply, ApiError>;
}

impl ChildTokens for FunctionCalls {
    fn get_token(&self, caller: &Caller<'_>, request: &TokenRequest) -> Result<Reply, ApiError> {
        let auth = caller.auth;
        let mut json = JsonWriter::new(JsonOptions::MINIFY);
        json.member_add_string("claim_id", &request.claim_id);
        json.member_add_string("machine_guid", &request.machine_guid);
        json.member_add_string("node_id", &request.node_id);
        json.member_add_string("user_role", auth.role.name());
        json.member_add_array("access");
        for name in access::names(auth.access) {
            json.add_array_item_string(name);
        }
        json.array_close();
        let account = (!auth.account_id.is_nil()).then_some(auth.account_id.as_bytes());
        json.member_add_uuid("cloud_account_id", account);
        json.member_add_string("client_name", &auth.user_name);
        self.run_restricted(caller, GET_TOKEN, GET_TOKEN_TIMEOUT, &json.finalize())
    }
}

/// The payload of the function: what is asked, and for which user.
fn parse_payload(payload: &[u8]) -> Result<(TokenRequest, Auth), (u16, String)> {
    let bad = |message: String| (400, message);
    if payload.is_empty() {
        let message = "No payload given, but a payload is required for this feature.";
        return Err(bad(message.into()));
    }
    let json: Value = serde_json::from_slice(payload).map_err(|e| (500, e.to_string()))?;
    let member = |name: &str, kind: &str| {
        json.get(name)
            .ok_or_else(|| bad(format!("missing {kind} '.{name}'")))
    };
    let id = |name: &str| match member(name, "UUID")? {
        Value::Null => Ok(Uuid::nil()),
        Value::String(text) => uuid(text).ok_or_else(|| bad(format!("invalid UUID '.{name}'"))),
        _ => Err(bad(format!("invalid type for UUID '.{name}'"))),
    };
    let claim_id = id("claim_id")?;
    let machine_guid = id("machine_guid")?;
    let node_id = id("node_id")?;
    let Value::String(role) = member("user_role", "enum")? else {
        return Err(bad("invalid type for '.user_role' enum".into()));
    };
    let Value::Array(names) = member("access", "array")? else {
        return Err(bad("invalid type for '.access' array".into()));
    };
    let mut bits = access::NONE;
    for (index, name) in names.iter().enumerate() {
        let Value::String(name) = name else {
            let message = format!("invalid type for '.access' at index {index}");
            return Err(bad(message));
        };
        bits |= access::from_name(name);
    }
    let account_id = id("cloud_account_id")?;
    let user_name = match member("client_name", "string")? {
        Value::String(name) => name.clone(),
        Value::Null => String::new(),
        other => other.to_string(),
    };
    let request = TokenRequest {
        claim_id: claim_id.to_string(),
        machine_guid: machine_guid.to_string(),
        node_id: node_id.to_string(),
    };
    let user = Auth {
        method: AuthMethod::Cloud,
        role: Role::from_name(role),
        access: bits,
        user_name,
        account_id,
    };
    Ok((request, user))
}

/// Both an endpoint and, for parents, a function: a clone is registered as that.
#[derive(Clone)]
pub struct BearerGetToken {
    pub cloud: Arc<dyn Cloud>,
    pub tokens: Arc<BearerTokens>,
    pub children: Arc<dyn ChildTokens>,
}

impl BearerGetToken {
    /// Registers the function `bearer_get_token` on the functions of the agent itself. `false` when they are closed.
    pub fn register(self, functions: &HostFunctions, agents: Arc<dyn Hosts>) -> bool {
        let definition = Definition {
            name: GET_TOKEN.as_bytes(),
            help: b"Get a bearer token for authenticated direct access to the agent",
            tags: b"hidden",
            timeout_s: GET_TOKEN_TIMEOUT,
            priority: 103,
            version: 0,
            access: Access(access::SIGNED_ID | access::SAME_SPACE | access::SENSITIVE_DATA),
        };
        let provider = local(move |call| {
            let payload = call.payload.as_deref().unwrap_or_default();
            self.answer_parent(&call.source, payload, &agents.localhost())
        });
        functions.register(Origin::Daemon, definition, provider)
    }

    /// The answer of the function to a parent, which `source` names: only one that Cloud asked is heard.
    fn answer_parent(&self, source: &str, payload: &[u8], agent: &Host) -> FunctionReply {
        if !source.starts_with("method=NC,") {
            return FunctionReply::error(400, "Bearer tokens can only be provided via NC.");
        }
        let (request, user) = match parse_payload(payload) {
            Ok(parsed) => parsed,
            Err((code, message)) => return FunctionReply::error(code, &message),
        };
        if !request
            .claim_id()
            .is_some_and(|id| self.cloud.is_claim_id_of_any(id))
        {
            return FunctionReply::error(400, "The request is for a different agent");
        }
        if !request.is_for(agent) {
            let message = "The request is missing or not matching local node UUIDs";
            return FunctionReply::error(400, message);
        }
        FunctionReply::json(200, self.issue(&user, agent))
    }

    fn issue(&self, user: &Auth, host: &Host) -> Vec<u8> {
        let issued = self.tokens.issue(user);
        let mut json = JsonWriter::new(JsonOptions::MINIFY);
        json.member_add_int64("status", 200);
        json.member_add_string("mg", host.machine_guid.to_string());
        json.member_add_boolean("bearer_protection", self.tokens.is_protected());
        json.member_add_uuid("token", Some(issued.token.as_bytes()));
        json.member_add_time_t("expiration", issued.expires);
        json.finalize()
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
            Ok(Reply::json(self.issue(caller.auth, &caller.host)))
        } else {
            self.children.get_token(caller, request)
        }
    }
}
