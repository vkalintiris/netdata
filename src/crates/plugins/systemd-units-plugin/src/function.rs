// SPDX-License-Identifier: GPL-3.0-or-later
//! The `systemd-list-units` Function.

use crate::{systemd, table};
use async_trait::async_trait;
use netdata_plugin_protocol::{FunctionCall, FunctionDeclaration, FunctionResult, HttpAccess};
use netdata_plugin_rt::{FunctionCallContext, ResultHandler};
use serde_json::{Value, json};
use std::time::{SystemTime, UNIX_EPOCH};
use tokio::sync::Semaphore;

pub(crate) const NAME: &str = "systemd-list-units";
const TIMEOUT_SECONDS: u32 = 30;
/// Each call asks systemd about every unit; more calls than this wait for their turn.
const MAX_CONCURRENT: usize = 2;

const HELP: &str = "systemd-units.plugin / systemd-list-units

View the status of systemd units

The following parameters are supported:

   help
      Shows this help message.

   info
      Describes the Function, without asking systemd anything.
      When `info` is requested, all other parameters are ignored.
";

pub(crate) fn declaration() -> FunctionDeclaration {
    FunctionDeclaration {
        global: true,
        name: NAME.to_string(),
        timeout: TIMEOUT_SECONDS,
        help: table::DESCRIPTION.to_string(),
        tags: Some("top".to_string()),
        access: Some(HttpAccess::SIGNED_ID | HttpAccess::SAME_SPACE | HttpAccess::SENSITIVE_DATA),
        priority: Some(100),
        version: None,
    }
}

pub(crate) struct ListUnits {
    turns: Semaphore,
}

impl Default for ListUnits {
    fn default() -> Self {
        Self {
            turns: Semaphore::new(MAX_CONCURRENT),
        }
    }
}

#[derive(Debug, PartialEq)]
enum Request {
    Units,
    Info,
    Help,
}

/// The first `info` or `help` of the arguments wins. A call with a payload, which the dashboard
/// makes, asks for `info` with a member of that name.
fn request(call: &FunctionCall) -> Request {
    for arg in &call.args {
        match arg.as_str() {
            "info" => return Request::Info,
            "help" => return Request::Help,
            _ => {}
        }
    }
    let payload = call
        .payload
        .as_deref()
        .and_then(|payload| serde_json::from_slice::<Value>(payload).ok());
    match payload {
        Some(payload) if payload["info"] == true => Request::Info,
        _ => Request::Units,
    }
}

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|now| now.as_secs())
        .unwrap_or_default()
}

/// Asks systemd and makes the response. The dashboard may keep it for a second.
pub(crate) async fn units_response() -> Result<Value, String> {
    let bus = systemd::connect()
        .await
        .map_err(|err| format!("cannot connect to the system bus: {err}"))?;
    let units = systemd::units(&bus)
        .await
        .map_err(|err| format!("cannot get the units of systemd: {err}"))?;
    Ok(table::response(&units, unix_now() + 1))
}

/// The status, content type, expiry and body of a result.
struct Response {
    status: u32,
    format: &'static str,
    expires: u64,
    body: String,
}

impl Response {
    fn json(value: &Value, expires: u64) -> Self {
        Self {
            status: 200,
            format: "application/json",
            expires,
            body: value.to_string(),
        }
    }

    fn error(status: u32, message: &str) -> Self {
        Self {
            status,
            format: "application/json",
            expires: 0,
            body: json!({"status": status, "errorMessage": message}).to_string(),
        }
    }
}

impl ListUnits {
    async fn answer(&self, request: Request) -> Response {
        match request {
            Request::Info => Response::json(&table::info(), unix_now() + 3600),
            Request::Help => Response {
                status: 200,
                format: "text/plain",
                expires: unix_now() + 3600,
                body: HELP.to_string(),
            },
            Request::Units => {
                // The semaphore is never closed.
                let _turn = self.turns.acquire().await;
                match units_response().await {
                    Ok(response) => Response::json(&response, unix_now() + 1),
                    Err(message) => {
                        tracing::error!("{message}");
                        Response::error(503, &message)
                    }
                }
            }
        }
    }
}

#[async_trait]
impl ResultHandler for ListUnits {
    async fn on_call(&self, ctx: FunctionCallContext, call: &FunctionCall) -> FunctionResult {
        let response = tokio::select! {
            response = self.answer(request(call)) => response,
            () = ctx.cancellation.cancelled() => Response::error(499, "Request cancelled."),
        };
        FunctionResult {
            transaction: call.transaction.clone(),
            status: response.status,
            format: response.format.to_string(),
            expires: response.expires,
            payload: response.body.into_bytes(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use netdata_plugin_rt::PluginRuntime;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    fn call(args: &[&str], payload: Option<&str>) -> FunctionCall {
        FunctionCall {
            transaction: "t".to_string(),
            timeout: 30,
            name: NAME.to_string(),
            args: args.iter().map(ToString::to_string).collect(),
            access: None,
            source: None,
            payload: payload.map(|payload| payload.as_bytes().to_vec()),
        }
    }

    #[test]
    fn requests() {
        assert_eq!(request(&call(&[], None)), Request::Units);
        assert_eq!(request(&call(&["info", "after:1"], None)), Request::Info);
        assert_eq!(request(&call(&["help"], None)), Request::Help);
        assert_eq!(request(&call(&[], Some("{\"info\":true}"))), Request::Info);
        assert_eq!(
            request(&call(&[], Some("{\"selections\":{}}"))),
            Request::Units
        );
        assert_eq!(request(&call(&[], Some("not json"))), Request::Units);
    }

    #[tokio::test]
    async fn the_plugin_declares_the_function_and_answers_info() {
        let (mut agent_in, plugin_in) = tokio::io::duplex(4096);
        let (plugin_out, mut agent_out) = tokio::io::duplex(65536);
        let mut plugin = PluginRuntime::with_streams("test", plugin_in, plugin_out);
        plugin.register_result_handler(declaration(), ListUnits::default());
        let input = format!("FUNCTION t1 30 \"{NAME} info\" 0x13 \"\"\nQUIT\n");
        agent_in.write_all(input.as_bytes()).await.unwrap();
        let mut output = String::new();
        let (run, read) = tokio::time::timeout(std::time::Duration::from_secs(5), async {
            tokio::join!(plugin.run(), agent_out.read_to_string(&mut output))
        })
        .await
        .unwrap();
        run.unwrap();
        read.unwrap();
        assert!(
            output.contains(
                "FUNCTION GLOBAL systemd-list-units 30 'View the status of systemd units' top 0x13 100\n"
            ),
            "{output}"
        );
        assert!(
            output.contains("FUNCTION_RESULT_BEGIN t1 200 application/json "),
            "{output}"
        );
        assert!(output.contains("\"accepted_params\":[]"), "{output}");
    }
}
