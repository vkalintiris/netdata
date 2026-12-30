// SPDX-License-Identifier: GPL-3.0-or-later
//! `/mcp` and `/sse`: a message in the body, its answer in the response, as JSON or as events. C: `adapters/`.

use std::fmt::Write;
use std::sync::Arc;

use nd_api::{Host, Mcp};
use nd_http::route::McpTransport;
use nd_http::{Auth, AuthMethod, ContentType, Later, Method, Request, Response, Role, access};
use serde_json::Value;
use uuid::Uuid;

use crate::{Client, Hooks, Server, rpc, wait};

const NO_KEY: &str = "MCP API key is required when bearer token protection is enabled";
const EMPTY: &str = "Empty request body";
const SSE_HEADERS: &str = "Cache-Control: no-cache\r\nConnection: keep-alive\r\n";
/// The value of the parameter of a query that has exactly this name. C takes any text that ends in it.
fn parameter<'a>(query: &'a str, name: &str) -> Option<&'a str> {
    query
        .split(['?', '&'])
        .filter_map(|pair| pair.split_once('='))
        .find_map(|(given, value)| (given == name).then_some(value))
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

/// How the responses of a request are put on the wire.
struct Frame {
    events: bool,
    /// Only `/mcp` names a session.
    session: Option<Uuid>,
}

impl Frame {
    fn write(&self, resp: &mut Response, responses: rpc::Responses) {
        if !self.events {
            match responses.text() {
                Some(text) => send(resp, 200, ContentType::Json, text),
                None => send(resp, 202, ContentType::TextPlain, ""),
            }
        } else if responses.list.is_empty() {
            send(resp, 202, ContentType::TextPlain, "");
        } else {
            let mut out = String::new();
            for response in &responses.list {
                event(&mut out, "message", response);
            }
            event(&mut out, "complete", "{}");
            resp.headers = SSE_HEADERS.into();
            send(resp, 200, ContentType::EventStream, out);
        }
        if let Some(session) = self.session {
            let _ = write!(resp.headers, "Mcp-Session-Id: {session}\r\n");
        }
    }
}

impl Server {
    /// Whether the request carries the key that opens everything.
    fn has_key(&self, req: &Request) -> bool {
        req.mcp_preview_key
            || self.deps.preview_key.as_ref().is_some_and(|key| {
                parameter(&req.query, "api_key").is_some_and(|given| key.verify(given.as_bytes()))
            })
    }

    pub(crate) fn client(&self, host: Arc<Host>, req: &Request, auth: Auth) -> Client {
        Client {
            host,
            auth,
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
        // no stream of the server's own is offered, which the protocol says with 405 to a `GET`
        if req.method != Method::Post {
            let name = if sse { "sse" } else { "mcp" };
            resp.text(405, format!("Unsupported HTTP method for /{name}\n"));
            resp.headers.push_str("Allow: POST, OPTIONS\r\n");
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
        let frame = Frame {
            events: sse
                || req.accept_sse
                || parameter(&req.query, "transport")
                    .is_some_and(|value| value.eq_ignore_ascii_case("sse")),
            session: (!sse).then(|| match req.mcp_session_id {
                id if id.is_nil() => Uuid::new_v4(),
                id => id,
            }),
        };
        // a client that leaves drops the answer that is not there yet, so nothing has to be asked
        let hooks = Hooks::default();
        let mut work = rpc::Work::new(message);
        let Some(first) = self.begin(&client, &mut work, &hooks) else {
            frame.write(resp, work.finish());
            // A list of tools takes many times the memory of what asks for it, and nothing else asks for room. What
            // ran without waiting has changed nothing, so a refusal is safe: the server answers 503.
            client.room.grow(resp.body.len());
            return;
        };
        let rest = self.clone().end(client, work, first, hooks);
        if req.can_wait() {
            resp.later = Some(Later::new(async move {
                let mut resp = Response::default();
                match rest.await {
                    Some(responses) => frame.write(&mut resp, responses),
                    None => resp.code = 500,
                }
                resp
            }));
            return;
        }
        match wait(&self.deps.functions.runtime, rest, &|| req.cancelled()).flatten() {
            Some(responses) => frame.write(resp, responses),
            None => resp.code = 500,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::parameter;

    #[test]
    fn a_parameter_is_found_by_its_whole_name_and_has_its_whole_value() {
        assert_eq!(parameter("?api_key=k", "api_key"), Some("k"));
        assert_eq!(parameter("?a=1&api_key=kjunk&b", "api_key"), Some("kjunk"));
        assert_eq!(parameter("?xapi_key=k", "api_key"), None);
        assert_eq!(parameter("?a=api_key=k", "api_key"), None);
    }
}
