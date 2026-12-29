// SPDX-License-Identifier: GPL-3.0-or-later
//! `/mcp` and `/sse`: a message in the body, its answer in the response, as JSON or as events. C: `adapters/`.

use std::fmt::Write;
use std::sync::Arc;

use nd_api::{Host, Mcp};
use nd_http::route::McpTransport;
use nd_http::{Auth, AuthMethod, ContentType, Method, Request, Response, Role, access};
use serde_json::Value;
use uuid::Uuid;

use crate::{Client, Hooks, Server, rpc};

const NO_KEY: &str = "MCP API key is required when bearer token protection is enabled";
const EMPTY: &str = "Empty request body";
const SSE_HEADERS: &str = "Cache-Control: no-cache\r\nConnection: keep-alive\r\n";
/// A key is this long; what a longer `api_key` has after it is not looked at.
const KEY_LENGTH: usize = 36;

/// The value of `name=` in a query, as C looks for it: anywhere in the text.
fn parameter<'a>(query: &'a str, name: &str) -> Option<&'a str> {
    let (_, rest) = query.split_once(name)?;
    rest.split('&').next()
}

fn event(out: &mut String, name: &str, data: &str) {
    let _ = write!(out, "event: {name}\ndata: {data}\n\n");
}

fn send(resp: &mut Response, code: u16, content_type: ContentType, body: impl Into<Vec<u8>>) {
    resp.code = code;
    resp.content_type = content_type;
    resp.body = body.into();
}

/// An error before there is a request to answer.
fn refuse(resp: &mut Response, events: bool, code: u16, data: &str) {
    if events {
        let mut out = String::new();
        event(&mut out, "error", data);
        resp.headers = SSE_HEADERS.into();
        send(resp, code, ContentType::EventStream, out);
    } else {
        send(resp, code, ContentType::Json, data);
    }
}

impl Server {
    /// Whether the request carries the key that opens everything.
    fn has_key(&self, req: &Request) -> bool {
        req.mcp_preview_key
            || self.deps.preview_key.as_ref().is_some_and(|key| {
                parameter(&req.query, "api_key=").is_some_and(|given| {
                    let given = given.as_bytes();
                    key.verify(&given[..given.len().min(KEY_LENGTH)])
                })
            })
    }

    pub(crate) fn client(&self, host: Arc<Host>, req: &Request, auth: Auth) -> Client {
        Client {
            host,
            auth,
            acl: req.acl,
            transport: req.client.transport,
            ip: req.client.ip.clone(),
            forwarded_for: req.forwarded_for.clone(),
            transaction: req.transaction,
            room: req.room(),
        }
    }
}

impl Mcp for Server {
    fn serve(&self, host: &Arc<Host>, transport: McpTransport, req: &Request, resp: &mut Response) {
        let sse = transport == McpTransport::Sse;
        if !matches!(req.method, Method::Get | Method::Post) {
            let name = if sse { "sse" } else { "mcp" };
            resp.text(405, format!("Unsupported HTTP method for /{name}\n"));
            return;
        }

        let key = self.has_key(req);
        if !key && (self.deps.bearer_protected)() {
            let text = if sse {
                NO_KEY.to_string()
            } else {
                rpc::refusal(&Value::Null, -32600, NO_KEY)
            };
            return refuse(resp, sse, 412, &text);
        }
        if req.body.is_empty() {
            let text = if sse {
                EMPTY.to_string()
            } else {
                rpc::refusal(&Value::Null, -32600, EMPTY)
            };
            return refuse(resp, sse, 400, &text);
        }
        let message = match rpc::parse(&req.body) {
            Ok(message) => message,
            Err(error) => {
                return refuse(resp, sse, 400, &rpc::refusal(&Value::Null, -32700, &error));
            }
        };

        let auth = if key {
            Auth {
                method: AuthMethod::God,
                role: Role::Admin,
                access: access::ALL,
                ..req.auth.clone()
            }
        } else {
            req.auth.clone()
        };
        let client = self.client(host.clone(), req, auth);
        let cancelled = |_: Option<&Value>| req.cancelled();
        let hooks = Hooks {
            cancelled: &cancelled,
            ..Hooks::default()
        };
        let responses = self.parsed(&client, &message, &hooks);

        let events = sse
            || req.accept_sse
            || parameter(&req.query, "transport=")
                .is_some_and(|value| value.eq_ignore_ascii_case("sse"));
        if events {
            if responses.list.is_empty() {
                send(resp, 202, ContentType::Json, "");
            } else {
                let mut out = String::new();
                for response in &responses.list {
                    event(&mut out, "message", response);
                }
                event(&mut out, "complete", "{}");
                resp.headers = SSE_HEADERS.into();
                send(resp, 200, ContentType::EventStream, out);
            }
        } else {
            match responses.text() {
                Some(text) => send(resp, 200, ContentType::Json, text),
                None => send(resp, 202, ContentType::Json, ""),
            }
        }
        if !sse {
            let session = match req.mcp_session_id {
                id if id.is_nil() => Uuid::new_v4(),
                id => id,
            };
            let _ = write!(resp.headers, "Mcp-Session-Id: {session}\r\n");
        }
    }
}
