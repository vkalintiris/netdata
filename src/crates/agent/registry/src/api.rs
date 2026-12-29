// SPDX-License-Identifier: GPL-3.0-or-later
//! `/api/v1/registry`: the parameters, the five actions and their answers
//! (`api_v1_registry()` and `registry_request_*_json()`).

use nd_text::datetime;
use nd_text::uuid::{self, Uuid};
use serde::Serialize;

use crate::files::valid_url;
use crate::store::{COOKIE_CHECK_PERSON, Seen};
use crate::{COOKIE_NAME, ContentType, Hello, Node, Registry, Request, Response};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Action {
    Hello,
    Access,
    Delete,
    Search,
    Switch,
}

impl Action {
    fn name(self) -> &'static str {
        match self {
            Action::Hello => "hello",
            Action::Access => "access",
            Action::Delete => "delete",
            Action::Search => "search",
            Action::Switch => "switch",
        }
    }
}

#[derive(Default)]
struct Params<'a> {
    action: Option<Action>,
    machine: Option<&'a str>,
    url: Option<&'a str>,
    name: Option<&'a str>,
    delete_url: Option<&'a str>,
    search_for: Option<&'a str>,
    to: Option<&'a str>,
}

/// A parameter without a value is a missing one; of repeated ones the last counts.
fn parse(query: &str) -> Params<'_> {
    let mut p = Params::default();
    let query = query.strip_prefix('?').unwrap_or(query);
    for (name, value) in query.split('&').filter_map(|t| t.split_once('=')) {
        if value.is_empty() {
            continue;
        }
        let slot = match name {
            "action" => {
                p.action = match value {
                    "hello" => Some(Action::Hello),
                    "access" => Some(Action::Access),
                    "delete" => Some(Action::Delete),
                    "search" => Some(Action::Search),
                    "switch" => Some(Action::Switch),
                    _ => p.action,
                };
                continue;
            }
            "machine" => &mut p.machine,
            "url" => &mut p.url,
            "name" => &mut p.name,
            "delete_url" => &mut p.delete_url,
            "for" => &mut p.search_for,
            "to" => &mut p.to,
            _ => continue,
        };
        *slot = Some(value);
    }
    p
}

/// One entry of `urls`: machine, URL, last seen in milliseconds, times seen, name.
type UrlRow<'a> = (String, &'a str, u64, u32, &'a str);

fn row<'a>(machine: &Uuid, url: &'a str, seen: Seen, name: &'a str) -> UrlRow<'a> {
    let last = u64::from(seen.last) * 1000;
    (uuid::unparse_lower(machine), url, last, seen.usages, name)
}

#[derive(Serialize)]
struct Answer<'a> {
    action: &'static str,
    status: &'static str,
    hostname: &'a str,
    machine_guid: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    person_guid: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    registry: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    urls: Option<Vec<UrlRow<'a>>>,
}

impl<'a> Answer<'a> {
    /// The members every JSON answer has.
    fn new(host: &'a Node, action: Action, status: &'static str) -> Self {
        Self {
            action: action.name(),
            status,
            hostname: &host.hostname,
            machine_guid: &host.machine_guid,
            person_guid: None,
            registry: None,
            urls: None,
        }
    }
}

#[derive(Serialize)]
struct NodeJson<'a> {
    machine_guid: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    node_id: Option<String>,
    hostname: &'a str,
}

#[derive(Serialize)]
struct AgentJson<'a> {
    machine_guid: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    node_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    claim_id: Option<&'a str>,
    bearer_protection: bool,
}

#[derive(Serialize)]
struct HelloJson<'a> {
    action: &'static str,
    status: &'static str,
    hostname: &'a str,
    machine_guid: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    node_id: Option<String>,
    agent: AgentJson<'a>,
    cloud_status: &'a str,
    cloud_base_url: &'a str,
    registry: &'a str,
    anonymous_statistics: bool,
    #[serde(rename = "X-Netdata-Auth")]
    x_netdata_auth: bool,
    nodes: Vec<NodeJson<'a>>,
}

fn json(status: u16, body: &impl Serialize) -> Response {
    Response {
        status,
        content_type: ContentType::Json,
        // strings, numbers and lists always serialize
        body: serde_json::to_vec(body).unwrap_or_default(),
        ..Response::default()
    }
}

fn text(status: u16, message: &str) -> Response {
    Response {
        status,
        content_type: ContentType::Text,
        body: message.into(),
        ..Response::default()
    }
}

fn failed(host: &Node, action: Action, status: u16) -> Response {
    json(status, &Answer::new(host, action, "failed"))
}

fn disabled(registry: &Registry, host: &Node, action: Action) -> Response {
    let mut answer = Answer::new(host, action, "disabled");
    answer.registry = Some(&registry.config.announce);
    json(200, &answer)
}

fn denied() -> Response {
    text(451, "You need to be authorized to access this resource")
}

fn bad_url() -> Response {
    text(400, "Invalid URL given in the request")
}

fn missing(action: Action, title: &str, needs: &str) -> Response {
    tracing::error!(
        "Invalid registry request - {} requires these parameters: {needs}",
        action.name()
    );
    text(400, &format!("Invalid registry {title} request."))
}

pub(crate) fn handle(
    registry: &Registry,
    request: &Request<'_>,
    host: &Node,
    hello: impl FnOnce() -> Hello,
) -> Response {
    let p = parse(request.query);

    if p.action == Some(Action::Hello) {
        let mut response = if request.can_access_dashboard {
            answer_hello(registry, request, host, &hello())
        } else {
            denied()
        };
        response.dashboard_hit = true;
        return response;
    }
    if !request.can_access_registry {
        return denied();
    }
    if request.do_not_track {
        return text(
            400,
            "Your web browser is sending 'DNT: 1' (Do Not Track). The registry requires persistent cookies on your browser to work.",
        );
    }

    let mut response = match p.action {
        Some(Action::Access) => match (p.machine, p.url, p.name) {
            (Some(machine), Some(url), Some(name)) => {
                access(registry, request, host, machine, url, name)
            }
            _ => return missing(Action::Access, "Access", "machine, url, name"),
        },
        Some(Action::Delete) => match (p.machine, p.url, p.delete_url) {
            (Some(machine), Some(url), Some(delete_url)) => {
                delete(registry, request, host, machine, url, delete_url)
            }
            _ => return missing(Action::Delete, "Delete", "machine, url, delete_url"),
        },
        Some(Action::Search) => match p.search_for {
            Some(machine) => search(registry, request, host, machine),
            None => return missing(Action::Search, "Search", "for"),
        },
        Some(Action::Switch) => match (p.machine, p.url, p.to) {
            (Some(machine), Some(url), Some(to)) => {
                switch(registry, request, host, machine, url, to)
            }
            _ => return missing(Action::Switch, "Switch", "machine, url, to"),
        },
        Some(Action::Hello) | None => {
            return text(
                400,
                "Invalid registry request - you need to set an action: hello, access, delete, search",
            );
        }
    };
    response.tracking_required = true;
    response
}

/// Whether the request says who the browser is, rightly or not.
fn identified(request: &Request<'_>) -> bool {
    !request.cookie.is_empty() || request.bearer.is_some()
}

/// The person the request names: by the cookie, else by the bearer token.
fn person_of(request: &Request<'_>) -> Option<Uuid> {
    if request.cookie.is_empty() {
        return request.bearer;
    }
    let person = uuid::parse(request.cookie);
    if person.is_none() {
        tracing::info!(
            "Registry: person guid '{}' is not a valid guid. Ignoring it.",
            request.cookie
        );
    }
    person
}

fn set_cookie(registry: &Registry, response: &mut Response, person: &Uuid, now: i64) {
    let config = &registry.config;
    let guid = uuid::unparse_lower(person);
    let expires = datetime::rfc7231(now.saturating_add(config.persons_expiration_s));
    let mut line = |before: &str, after: &str| {
        response.headers.push_str(&format!(
            "Set-Cookie: {COOKIE_NAME}={guid}; {before}Expires={expires}{after}\r\n"
        ));
    };

    line("", "");
    line("SameSite=Strict; ", "");
    if config.secure_cookies {
        line("", "; SameSite=None; Secure");
    }
    if !config.domain.is_empty() {
        let domain = format!("; Domain={}", config.domain);
        line("", &domain);
        line("", &format!("{domain}; SameSite=Strict"));
        if config.secure_cookies {
            line("", &format!("{domain}; SameSite=None; Secure"));
        }
    }
    response.has_cookies = true;
}

fn answer_hello(
    registry: &Registry,
    request: &Request<'_>,
    host: &Node,
    hello: &Hello,
) -> Response {
    let node_id = |id: Option<Uuid>| {
        id.filter(|id| !uuid::is_null(id))
            .map(|id| uuid::unparse_lower(&id))
    };
    let answer = HelloJson {
        action: Action::Hello.name(),
        status: "ok",
        hostname: &host.hostname,
        machine_guid: &host.machine_guid,
        node_id: node_id(host.node_id),
        agent: AgentJson {
            machine_guid: &hello.agent_machine_guid,
            node_id: node_id(hello.agent_node_id),
            claim_id: hello.claim_id.as_deref(),
            bearer_protection: hello.bearer_protection,
        },
        cloud_status: hello.cloud_status,
        cloud_base_url: &hello.cloud_base_url,
        registry: &registry.config.announce,
        anonymous_statistics: !request.do_not_track && hello.anonymous_statistics,
        x_netdata_auth: true,
        nodes: hello
            .nodes
            .iter()
            .map(|n| NodeJson {
                machine_guid: &n.machine_guid,
                node_id: node_id(n.node_id),
                hostname: &n.hostname,
            })
            .collect(),
    };
    json(200, &answer)
}

fn access(
    registry: &Registry,
    request: &Request<'_>,
    host: &Node,
    machine: &str,
    url: &str,
    name: &str,
) -> Response {
    let Some(mut db) = registry.lock() else {
        return disabled(registry, host, Action::Access);
    };
    if !valid_url(url) {
        return bad_url();
    }
    let when = request.now as u32;
    let limits = db.limits;
    let machine = uuid::parse(machine);
    if machine.is_none() {
        tracing::info!("REGISTRY: machine guid is not a valid guid. Ignoring it.");
    }

    // a browser without a cookie first proves that it keeps one
    if registry.config.verify_cookies && !identified(request) {
        if let Some(machine) = machine {
            let check = Some(COOKIE_CHECK_PERSON);
            let entry = db.store.access(check, machine, url, name, when, limits);
            db.record(&entry, request.now);
        }
        let mut answer = Answer::new(host, Action::Access, "redirect");
        answer.person_guid = Some(uuid::unparse_lower(&COOKIE_CHECK_PERSON));
        answer.registry = Some(&registry.config.announce);
        let mut response = json(200, &answer);
        set_cookie(registry, &mut response, &COOKIE_CHECK_PERSON, request.now);
        return response;
    }

    let Some(machine) = machine else {
        return failed(host, Action::Access, 500);
    };
    // it kept the cookie of the check: now it gets its own
    let person = person_of(request).filter(|p| *p != COOKIE_CHECK_PERSON);
    let entry = db.store.access(person, machine, url, name, when, limits);
    db.record(&entry, request.now);

    let mut answer = Answer::new(host, Action::Access, "ok");
    answer.person_guid = Some(uuid::unparse_lower(&entry.person));
    let urls = db.store.persons.get(&entry.person).into_iter();
    answer.urls = Some(
        urls.flat_map(|p| p.urls.iter().rev())
            .map(|(url, u)| row(&u.machine, url, u.seen, &u.name))
            .collect(),
    );
    let mut response = json(200, &answer);
    set_cookie(registry, &mut response, &entry.person, request.now);
    response
}

fn delete(
    registry: &Registry,
    request: &Request<'_>,
    host: &Node,
    machine: &str,
    url: &str,
    delete_url: &str,
) -> Response {
    let Some(mut db) = registry.lock() else {
        return disabled(registry, host, Action::Delete);
    };
    if !valid_url(url) {
        return bad_url();
    }
    let limits = db.limits;
    let entry = match (person_of(request), uuid::parse(machine)) {
        (Some(person), Some(machine)) => db.store.delete(person, machine, url, delete_url, limits),
        _ => Err("invalid GUID"),
    };
    match entry {
        Ok(entry) => {
            db.record(&entry, request.now);
            json(200, &Answer::new(host, Action::Delete, "ok"))
        }
        Err(why) => {
            tracing::info!(
                "Registry Delete Request: {why}, url '{url}', delete url '{delete_url}'"
            );
            failed(host, Action::Delete, 400)
        }
    }
}

fn search(registry: &Registry, request: &Request<'_>, host: &Node, machine: &str) -> Response {
    let Some(db) = registry.lock() else {
        return disabled(registry, host, Action::Search);
    };
    if !identified(request) {
        return failed(host, Action::Search, 400);
    }
    let found = person_of(request).zip(uuid::parse(machine));
    let Some((guid, (machine, name))) =
        found.and_then(|(person, guid)| Some((guid, db.store.search(person, guid)?)))
    else {
        return failed(host, Action::Search, 404);
    };
    let mut answer = Answer::new(host, Action::Search, "ok");
    let urls = machine.urls.iter().rev();
    answer.urls = Some(
        urls.map(|(url, seen)| row(&guid, url, *seen, name))
            .collect(),
    );
    json(200, &answer)
}

/// Makes the browser another person: both must have been to the machine.
fn switch(
    registry: &Registry,
    request: &Request<'_>,
    host: &Node,
    machine: &str,
    url: &str,
    to: &str,
) -> Response {
    let Some(db) = registry.lock() else {
        return disabled(registry, host, Action::Switch);
    };
    if !identified(request) {
        return text(400, "Who are you? Person GUID is missing");
    }
    if !valid_url(url) {
        return bad_url();
    }

    // each refusal has its own status code
    let refused = |status| failed(host, Action::Switch, status);
    let persons = &db.store.persons;
    let Some(old) = person_of(request).and_then(|p| persons.get(&p)) else {
        return refused(430);
    };
    let Some((to, new)) = uuid::parse(to).and_then(|p| Some((p, persons.get(&p)?))) else {
        return refused(431);
    };
    let Some(machine) = uuid::parse(machine).filter(|m| db.store.machines.contains_key(m)) else {
        return refused(432);
    };
    if !old.knows(&machine) {
        return refused(433);
    }
    if !new.knows(&machine) {
        return refused(434);
    }

    let mut answer = Answer::new(host, Action::Switch, "ok");
    answer.person_guid = Some(uuid::unparse_lower(&to));
    let mut response = json(200, &answer);
    set_cookie(registry, &mut response, &to, request.now);
    response
}
