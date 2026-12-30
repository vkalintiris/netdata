// SPDX-License-Identifier: GPL-3.0-or-later
//! The replies of the HTTPS exchanges before MQTT: `/env`, the OTP challenge and password, and the
//! error body they share (`aclk_otp.c`). And the topics of the password reply (`aclk_util.c`).

use std::collections::HashMap;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use nd_cloud_proto::Topic;
use serde_json::Value;
use uuid::Uuid;
use zeroize::Zeroizing;

/// Length of an RSA 2048 challenge.
const CHALLENGE: usize = 256;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct BackoffParams {
    pub(crate) base: u32,
    pub(crate) min_s: u64,
    pub(crate) max_s: u64,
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
    pub(crate) auth_endpoint: String,
    /// The alternative is the JSON protocol, which is gone.
    pub(crate) proto_encoding: bool,
    /// The first MQTT 5 transport.
    pub(crate) mqtt5_endpoint: Option<String>,
    pub(crate) backoff: BackoffParams,
    pub(crate) capabilities: Vec<String>,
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
    pub(crate) ban: bool,
    pub(crate) retry_delay_s: Option<u64>,
}

/// As `aclk_parse_otp_error()`: a body without the code, key and message is not an error reply of
/// Cloud, and dictates nothing. Neither does one with a ban or a delay of the wrong type.
pub(crate) fn parse_refusal(body: &[u8]) -> Refusal {
    let Ok(json) = serde_json::from_slice::<Value>(body) else {
        tracing::error!("ACLK: the error response of Cloud is not JSON");
        return Refusal::default();
    };
    let text = |key| {
        let value = json.get(key).and_then(Value::as_str);
        if value.is_none() {
            tracing::error!("ACLK: the error response of Cloud has no text \"{key}\"");
        }
        value
    };
    let (Some(code), Some(key), Some(message)) =
        (text("errorCode"), text("errorMsgKey"), text("errorMessage"))
    else {
        return Refusal::default();
    };
    let ban = json.get("errorNonRetryable").map(Value::as_bool);
    let delay = json.get("errorRetryDelaySeconds").map(Value::as_i64);
    if ban == Some(None) || delay == Some(None) {
        tracing::error!("ACLK: the error response of Cloud has a value of the wrong type");
        return Refusal::default();
    }
    let refusal = Refusal {
        ban: ban.flatten() == Some(true),
        // C's `int`
        retry_delay_s: delay
            .flatten()
            .filter(|s| *s > 0)
            .map(|s| s.min(i64::from(i32::MAX)) as u64),
    };
    tracing::error!(
        "ACLK: Cloud returned EC=\"{code}\", Msg-Key:\"{key}\", Msg:\"{message}\", BlockRetry:{}, \
         Backoff:{}s",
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

/// The login of one session, wiped when dropped.
pub(crate) struct Password {
    pub(crate) client_id: Zeroizing<String>,
    pub(crate) username: Zeroizing<String>,
    pub(crate) password: Zeroizing<String>,
    pub(crate) topics: Topics,
}

pub(crate) fn parse_password(body: &[u8], claim_id: Uuid) -> Result<Password, &'static str> {
    let mut json: Value = serde_json::from_slice(body).map_err(|_| "not JSON")?;
    // moved out, so that no copy stays behind
    let mut text = |key| match json.get_mut(key).map(Value::take) {
        Some(Value::String(s)) => Some(Zeroizing::new(s)),
        _ => None,
    };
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
    // C takes no session that lacks one: without it something of the node would never reach Cloud
    let mut compulsory = Topic::ALL.iter().filter(|t| t.is_compulsory());
    if let Some(missing) = compulsory.find(|t| !topics.contains_key(t)) {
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

    fn refusal(members: &str) -> (bool, Option<u64>) {
        let texts = r#""errorCode":"c","errorMsgKey":"k","errorMessage":"m""#;
        let r = parse_refusal(format!("{{{texts},{members}}}").as_bytes());
        (r.ban, r.retry_delay_s)
    }

    #[test]
    fn a_password_reply_needs_every_compulsory_topic() {
        let reply = |lacking: Option<Topic>| {
            let topics: Vec<Value> = Topic::ALL
                .iter()
                .filter(|topic| Some(**topic) != lacking)
                .map(|t| serde_json::json!({"name": t.name(), "topic": "/#{claim_id}/t"}))
                .collect();
            let body = serde_json::json!({
                "clientID": "c", "username": "u", "password": "p", "topics": topics,
            });
            parse_password(body.to_string().as_bytes(), Uuid::nil()).is_ok()
        };
        assert!(reply(None));
        for topic in Topic::ALL {
            assert_eq!(
                reply(Some(*topic)),
                !topic.is_compulsory(),
                "{}",
                topic.name()
            );
        }
    }

    #[test]
    fn a_refusal_bans_or_delays() {
        assert_eq!(refusal(r#""errorNonRetryable":true"#), (true, None));
        assert_eq!(
            refusal(r#""errorRetryDelaySeconds":30,"errorNonRetryable":false"#),
            (false, Some(30))
        );
    }

    // outcomes of aclk_parse_otp_error()
    #[test]
    fn a_body_that_is_not_an_error_of_cloud_dictates_nothing() {
        for body in [
            r#"{"errorNonRetryable":true,"errorRetryDelaySeconds":30}"#,
            r#"{"errorCode":"c","errorMsgKey":"k","errorNonRetryable":true}"#,
            r#"{"errorCode":1,"errorMsgKey":"k","errorMessage":"m","errorNonRetryable":true}"#,
        ] {
            assert_eq!(parse_refusal(body.as_bytes()), Refusal::default(), "{body}");
        }
        for members in [
            r#""errorNonRetryable":"true","errorRetryDelaySeconds":30"#,
            r#""errorNonRetryable":true,"errorRetryDelaySeconds":1.5"#,
        ] {
            assert_eq!(refusal(members), (false, None), "{members}");
        }
    }
}
