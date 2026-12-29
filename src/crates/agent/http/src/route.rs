//! The path dispatch of `web_client_process_url()`: API versions, host selection, dashboard
//! version prefixes and static files. The endpoints belong to the caller.

use uuid::Uuid;

use crate::acl::Acl;
use crate::files::{PathHints, StaticFiles, redirect_to_slash};
use crate::protocol::{ContentType, html_escape};
use crate::request::Request;
use crate::response::Response;

const MAX_HOST_SELECTIONS: usize = 2;
const PATH_MAX: usize = 4096;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ApiVersion {
    V1,
    V2,
    V3,
}

impl ApiVersion {
    fn from_name(name: &str) -> Option<Self> {
        match name {
            "v1" => Some(Self::V1),
            "v2" => Some(Self::V2),
            "v3" => Some(Self::V3),
            _ => None,
        }
    }
}

/// The `/mcp` and `/sse` transports.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum McpTransport {
    Http,
    Sse,
}

/// What a path leads to, whatever the host.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Target<'a> {
    /// `/api/vN/<path>`
    Api(ApiVersion, &'a str),
    Mcp,
    /// Files, `netdata.conf`, and everything that [`dispatch`] refuses by itself.
    Other,
}

/// Where [`dispatch`] takes a request, without looking for the host.
pub fn target(req: &Request) -> Target<'_> {
    let mut rest = Some(truncated(&req.path));
    loop {
        match token(&mut rest, &['/', '?']) {
            Some("api") => {
                let version = token(&mut rest, &['/']).and_then(ApiVersion::from_name);
                return match (version, rest) {
                    (Some(version), Some(path)) => Target::Api(version, path),
                    _ => Target::Other,
                };
            }
            Some("mcp" | "sse") => return Target::Mcp,
            Some("host" | "node") => {
                token(&mut rest, &['/']);
            }
            Some("v0" | "v1" | "v2" | "v3") => {}
            _ => return Target::Other,
        }
    }
}

/// The endpoints behind the paths, and the hosts they can be asked about.
pub trait Api {
    type Host;

    fn localhost(&self) -> Self::Host;
    fn is_localhost(&self, host: &Self::Host) -> bool;
    fn host_by_guid(&self, guid: &str) -> Option<Self::Host>;
    fn host_by_node_id(&self, node_id: &str) -> Option<Self::Host>;
    fn host_by_hostname(&self, hostname: &str) -> Option<Self::Host>;

    /// `/api/vN/<path>`; `path` is what follows the version, `None` when nothing does.
    fn api(
        &self,
        host: &Self::Host,
        version: ApiVersion,
        path: Option<&str>,
        req: &Request,
        resp: &mut Response,
    );

    fn netdata_conf(&self, req: &Request, resp: &mut Response);

    fn mcp(&self, host: &Self::Host, transport: McpTransport, req: &Request, resp: &mut Response);

    /// The agent is shutting down.
    fn stopping(&self) -> bool {
        false
    }
}

/// The next non empty token; the rest is `None` when no delimiter followed it.
fn token<'a>(rest: &mut Option<&'a str>, delimiters: &[char]) -> Option<&'a str> {
    loop {
        let s = (*rest)?;
        let (tok, tail) = match s.split_once(delimiters) {
            Some((tok, tail)) => (tok, Some(tail)),
            None => (s, None),
        };
        *rest = tail;
        if !tok.is_empty() {
            return Some(tok);
        }
    }
}

struct Walk<'a, A: Api> {
    api: &'a A,
    files: Option<&'a StaticFiles>,
    req: &'a Request,
    selections: usize,
    hints: PathHints,
}

impl<A: Api> Walk<'_, A> {
    fn url(&mut self, host: A::Host, path: &str, resp: &mut Response) {
        if self.api.stopping() {
            resp.service_unavailable();
            return;
        }
        let mut rest = Some(path);
        match token(&mut rest, &['/', '?']) {
            Some("api") => self.api_request(&host, rest, resp),
            Some(name @ ("mcp" | "sse")) => {
                if !self.req.acl.contains(Acl::MCP) {
                    resp.denied_by_acl();
                    return;
                }
                let transport = if name == "mcp" {
                    McpTransport::Http
                } else {
                    McpTransport::Sse
                };
                self.api.mcp(&host, transport, self.req, resp);
            }
            Some(by @ ("host" | "node")) => {
                if let Some(path) = self.switch_host(&host, rest, by == "node", resp) {
                    self.url(path.0, &path.1, resp);
                }
            }
            Some(v @ ("v0" | "v1" | "v2" | "v3")) => {
                if self.hints.version.is_some() {
                    resp.text(400, "Multiple dashboard versions given at the URL.");
                    return;
                }
                self.hints.version = Some(v.as_bytes()[1] - b'0');
                self.url(host, rest.unwrap_or_default(), resp);
            }
            Some("netdata.conf") => {
                if !self.req.acl.contains(Acl::NETDATACONF) {
                    resp.denied_by_acl();
                    return;
                }
                resp.content_type = ContentType::TextPlain;
                resp.body.clear();
                resp.code = 200;
                self.api.netdata_conf(self.req, resp);
            }
            _ => {
                resp.body.clear();
                if let Some(files) = self.files {
                    files.serve(path, self.hints, self.req, resp);
                }
            }
        }
    }

    fn api_request(&mut self, host: &A::Host, mut rest: Option<&str>, resp: &mut Response) {
        let version = match token(&mut rest, &['/']) {
            Some(name) => match ApiVersion::from_name(name) {
                Some(version) => version,
                None => {
                    let message = format!("Unsupported API version: {}", html_escape(name));
                    resp.html(404, message);
                    return;
                }
            },
            None => {
                resp.text(400, "Which API version?");
                return;
            }
        };
        resp.cacheable = false;
        self.api.api(host, version, rest, self.req, resp);
    }

    /// The selected host and the remaining path, or an answer in `resp`.
    fn switch_host(
        &mut self,
        current: &A::Host,
        mut rest: Option<&str>,
        by_node_id: bool,
        resp: &mut Response,
    ) -> Option<(A::Host, String)> {
        // localhost can be selected by name, so the host alone does not limit the nesting
        if !self.api.is_localhost(current) || self.selections >= MAX_HOST_SELECTIONS {
            resp.text(400, "Nesting of hosts is not allowed.");
            return None;
        }
        self.selections += 1;

        let tok = token(&mut rest, &['/']);
        if let Some(tok) = tok {
            let api = self.api;
            let found = if by_node_id {
                api.host_by_node_id(tok).or_else(|| api.host_by_guid(tok))
            } else {
                api.host_by_guid(tok).or_else(|| api.host_by_node_id(tok))
            }
            .or_else(|| api.host_by_hostname(tok))
            .or_else(|| {
                // a machine GUID may come in another case
                let guid = Uuid::try_parse(tok).ok().filter(|_| tok.len() == 36)?;
                api.host_by_guid(&guid.to_string())
            });
            if let Some(host) = found {
                let Some(rest) = rest else {
                    redirect_to_slash(self.req, resp);
                    return None;
                };
                return Some((host, format!("/{rest}")));
            }
        }
        let message = format!(
            "This netdata does not maintain a database for host: {}",
            html_escape(tok.unwrap_or_default())
        );
        resp.html(404, message);
        None
    }
}

fn truncated(path: &str) -> &str {
    let mut end = path.len().min(PATH_MAX);
    while !path.is_char_boundary(end) {
        end -= 1;
    }
    &path[..end]
}

/// Dispatches a request by its path.
pub fn dispatch<A: Api>(api: &A, files: &StaticFiles, req: &Request, resp: &mut Response) {
    let path = truncated(&req.path);
    let mut walk = Walk {
        api,
        files: Some(files),
        req,
        selections: 0,
        hints: PathHints::of(path),
    };
    walk.url(api.localhost(), path, resp);
}

/// The dispatch of a request relayed by Netdata Cloud: only the API, with host selection.
pub fn dispatch_cloud<A: Api>(api: &A, req: &Request, resp: &mut Response) {
    let mut walk = Walk {
        api,
        files: None,
        req,
        selections: 0,
        hints: PathHints::default(),
    };
    let mut host = api.localhost();
    let mut path = req.path.clone();
    loop {
        let mut rest = Some(path.as_str());
        match token(&mut rest, &['/', '?']) {
            Some("api") => {
                walk.api_request(&host, rest, resp);
                return;
            }
            Some(by @ ("host" | "node")) => {
                let Some(next) = walk.switch_host(&host, rest, by == "node", resp) else {
                    return;
                };
                (host, path) = next;
            }
            _ => {
                resp.html(404, "Unknown API endpoint.");
                return;
            }
        }
    }
}
