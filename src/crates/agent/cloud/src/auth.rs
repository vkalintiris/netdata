// SPDX-License-Identifier: GPL-3.0-or-later
//! The replies of the HTTPS exchanges before MQTT: `/env`, the OTP challenge and password, and the
//! error body they share (`aclk_otp.c`). And the topics of the password reply (`aclk_util.c`).

use std::collections::HashMap;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use nd_cloud_proto::Topic;
use serde_json::Value;
use uuid::Uuid;

/// Length of an RSA 2048 challenge.
const CHALLENGE: usize = 256;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct BackoffParams {
    pub base: u32,
    pub min_s: u64,
    pub max_s: u64,
}

impl Default for BackoffParams {
    fn default() -> Self {
        Self {
            base: 2,
            min_s: 0,
            max_s: 1024,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Env {
    pub auth_endpoint: String,
    /// The alternative is the JSON protocol, which is gone.
    pub proto_encoding: bool,
    /// The first MQTT 5 transport.
    pub mqtt5_endpoint: Option<String>,
    pub backoff: BackoffParams,
    pub capabilities: Vec<String>,
}

pub(crate) fn parse_env(body: &[u8]) -> Result<Env, &'static str> {
    let json: Value = serde_json::from_slice(body).map_err(|_| "not JSON")?;
    let text = |v: &Value, key| v.get(key).and_then(Value::as_str).map(str::to_string);

    let auth_endpoint = text(&json, "authEndpoint").ok_or("authEndpoint is compulsory")?;
    let proto_encoding = match text(&json, "encoding").as_deref() {
        Some("proto") => true,
        Some("json") => false,
        _ => return Err("encoding is compulsory"),
    };

    let mut known = 0;
    let mut mqtt5_endpoint = None;
    let transports = json.get("transports").and_then(Value::as_array);
    for transport in transports.into_iter().flatten() {
        let kind = text(transport, "type").ok_or("transport type not set")?;
        let endpoint = text(transport, "endpoint").ok_or("transport endpoint is missing")?;
        match kind.as_str() {
            "MQTTv5" => {
                known += 1;
                mqtt5_endpoint.get_or_insert(endpoint);
            }
            "MQTTv3" => known += 1,
            _ => tracing::info!("ACLK: ignoring transport of unknown type \"{kind}\""),
        }
    }
    if known == 0 {
        return Err("env has to return at least one transport");
    }

    let backoff = json.get("backoff").ok_or("backoff is compulsory")?;
    let number = |key, min: u64, max: u64, default: Option<u64>| match backoff.get(key) {
        None => default.ok_or("backoff parameter is missing"),
        Some(v) => v
            .as_u64()
            .filter(|v| (min..=max).contains(v))
            .ok_or("backoff parameter is out of range"),
    };
    let max = i32::MAX as u64;
    let defaults = BackoffParams::default();
    let backoff = BackoffParams {
        base: number("base", 1, 10, None)? as u32,
        // a missing maximum would be zero in C, which retries without any delay
        max_s: number("maxSeconds", 500, max, Some(defaults.max_s))?,
        min_s: number("minSeconds", 0, max, Some(defaults.min_s))?,
    };

    let capabilities = json
        .get("capabilities")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|v| v.as_str().map(str::to_string))
        .collect();

    Ok(Env {
        auth_endpoint,
        proto_encoding,
        mqtt5_endpoint,
        backoff,
        capabilities,
    })
}

/// What Cloud can dictate in the body of a failed request.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Refusal {
    pub ban: bool,
    pub retry_delay_s: Option<u64>,
}

pub(crate) fn parse_refusal(body: &[u8]) -> Refusal {
    let Ok(json) = serde_json::from_slice::<Value>(body) else {
        tracing::error!("ACLK: the error response of Cloud is not JSON");
        return Refusal::default();
    };
    let text = |key| json.get(key).and_then(Value::as_str).unwrap_or("-");
    let refusal = Refusal {
        ban: json.get("errorNonRetryable").and_then(Value::as_bool) == Some(true),
        retry_delay_s: json
            .get("errorRetryDelaySeconds")
            .and_then(Value::as_u64)
            .filter(|s| *s > 0),
    };
    tracing::error!(
        "ACLK: Cloud returned EC=\"{}\", Msg-Key:\"{}\", Msg:\"{}\", BlockRetry:{}, Backoff:{}s",
        text("errorCode"),
        text("errorMsgKey"),
        text("errorMessage"),
        refusal.ban,
        refusal.retry_delay_s.map_or(-1, |s| s as i64),
    );
    refusal
}

pub(crate) fn parse_challenge(body: &[u8]) -> Option<Vec<u8>> {
    let json: Value = serde_json::from_slice(body).ok()?;
    let challenge = STANDARD.decode(json.get("challenge")?.as_str()?).ok()?;
    (challenge.len() == CHALLENGE).then_some(challenge)
}

/// The topics of this Agent. Those without the place for the claim id are unusable and absent.
pub(crate) type Topics = HashMap<Topic, String>;

/// The topics this crate subscribes or publishes to whatever the daemon does. Without them the
/// session is useless.
const REQUIRED: [Topic; 3] = [Topic::Command, Topic::CommandV1, Topic::AgentConnection];

pub(crate) struct Password {
    pub client_id: String,
    pub username: String,
    pub password: String,
    pub topics: Topics,
}

pub(crate) fn parse_password(body: &[u8], claim_id: Uuid) -> Result<Password, &'static str> {
    let json: Value = serde_json::from_slice(body).map_err(|_| "not JSON")?;
    let text = |key| json.get(key).and_then(Value::as_str).map(str::to_string);
    let client_id = text("clientID").ok_or("clientID is compulsory")?;
    let username = text("username").ok_or("username is compulsory")?;
    let password = text("password").ok_or("password is compulsory")?;

    let claim_id = claim_id.to_string();
    let mut topics = Topics::new();
    let list = json.get("topics").and_then(Value::as_array);
    for entry in list.into_iter().flatten() {
        let name = entry.get("name").and_then(Value::as_str);
        let template = entry.get("topic").and_then(Value::as_str);
        if let Some(topic) = name.and_then(Topic::from_name)
            && let Some(template) = template
            && template.contains("#{claim_id}")
        {
            topics
                .entry(topic)
                .or_insert_with(|| template.replacen("#{claim_id}", &claim_id, 1));
        }
    }
    if let Some(missing) = REQUIRED.iter().find(|t| !topics.contains_key(t)) {
        tracing::error!("ACLK: missing compulsory topic \"{}\"", missing.name());
        return Err("missing compulsory topic");
    }
    Ok(Password {
        client_id,
        username,
        password,
        topics,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn garbage_from_cloud_is_refused_without_a_panic() {
        let claim_id = Uuid::nil();
        let deep = "[".repeat(100_000);
        for body in [
            "",
            "null",
            "[]",
            "{}",
            "{\"authEndpoint\":1,\"topics\":{},\"challenge\":[]}",
            "{\"clientID\":\"c\",\"username\":\"u\",\"password\":\"p\",\"topics\":[null,1,{}]}",
            &deep,
            "\u{0}\u{1}",
        ] {
            let body = body.as_bytes();
            assert!(parse_env(body).is_err());
            assert_eq!(parse_challenge(body), None);
            assert!(parse_password(body, claim_id).is_err());
            let refusal = parse_refusal(body);
            assert!(!refusal.ban && refusal.retry_delay_s.is_none());
        }
    }

    #[test]
    fn a_refusal_bans_or_delays() {
        let ban = parse_refusal(br#"{"errorNonRetryable":true}"#);
        assert!(ban.ban);
        let later = parse_refusal(br#"{"errorRetryDelaySeconds":30,"errorNonRetryable":false}"#);
        assert_eq!((later.ban, later.retry_delay_s), (false, Some(30)));
    }
}
