// SPDX-License-Identifier: GPL-3.0-or-later
//! What the registry answers: cookies, identities, refusals and names.

use nd_registry::{ContentType, Registry, Statistics};
use serde_json::json;
use tempfile::TempDir;

use crate::{A, AGENT, B, DUMMY, P, access, body, config, from_c, get, request, row, send, urls};

#[test]
fn checks_cookie_support_first() {
    let dir = TempDir::new().unwrap();
    let registry = Registry::open(config(dir.path()));
    let query = access(A, "http://one.example/", "one");

    let response = get(&registry, &query, "");
    assert_eq!(response.status, 200);
    assert!(response.has_cookies && response.tracking_required);
    let answer = body(&response);
    assert_eq!(
        answer,
        json!({"action": "access", "status": "redirect", "hostname": "registry-host",
               "machine_guid": AGENT, "person_guid": DUMMY, "registry": "http://registry.example:19999"})
    );
    // C: rfc7231 date, a year from now
    let expires = "Wed, 29 Dec 2027 18:46:40 GMT";
    assert_eq!(
        response.headers,
        format!(
            "Set-Cookie: netdata_registry_id={DUMMY}; Expires={expires}\r\n\
             Set-Cookie: netdata_registry_id={DUMMY}; SameSite=Strict; Expires={expires}\r\n\
             Set-Cookie: netdata_registry_id={DUMMY}; Expires={expires}; SameSite=None; Secure\r\n"
        )
    );

    // the browser brings the cookie back: it gets its own GUID, and only that visit is listed
    let answer = body(&get(&registry, &query, DUMMY));
    let person = answer["person_guid"].as_str().unwrap().to_string();
    assert_ne!(person, DUMMY);
    assert_eq!(urls(&answer), [row(A, "http://one.example/", 1, "one")]);

    let statistics = registry.statistics().unwrap();
    assert_eq!(
        (statistics.persons, statistics.machines, statistics.sessions),
        (2, 1, 2)
    );
    assert_eq!((statistics.persons_urls, statistics.machines_urls), (1, 1));
}

#[test]
fn the_cookies_follow_the_configuration() {
    let dir = TempDir::new().unwrap();
    let mut config = config(dir.path());
    config.domain = "example.org".into();
    config.secure_cookies = false;
    let registry = Registry::open(config);
    let response = get(&registry, &access(A, "http://one.example/", "one"), "");
    let expires = "Wed, 29 Dec 2027 18:46:40 GMT";
    let cookie = format!("Set-Cookie: netdata_registry_id={DUMMY}; ");
    assert_eq!(
        response.headers,
        format!(
            "{cookie}Expires={expires}\r\n\
             {cookie}SameSite=Strict; Expires={expires}\r\n\
             {cookie}Expires={expires}; Domain=example.org\r\n\
             {cookie}Expires={expires}; Domain=example.org; SameSite=Strict\r\n"
        )
    );
}

#[test]
fn switches_identity() {
    let dir = from_c();
    let mut config = config(dir.path());
    config.verify_cookies = false;
    let registry = Registry::open(config);
    let other = body(&get(
        &registry,
        &access(A, "http://other.example/", "o"),
        "",
    ));
    let other = other["person_guid"].as_str().unwrap().to_string();
    let unknown = "eeeeeeee-1111-4222-8333-000000000005";

    let switch = |machine: &str, to: &str, cookie: &str| {
        let query = format!("action=switch&machine={machine}&url=http://x&to={to}");
        get(&registry, &query, cookie)
    };
    for (status, machine, to, cookie) in [
        (430, A, other.as_str(), unknown),
        (431, A, unknown, P),
        (432, unknown, other.as_str(), P),
        (433, B, P, other.as_str()),
        (434, B, other.as_str(), P),
    ] {
        let response = switch(machine, to, cookie);
        assert_eq!(response.status, status);
        assert_eq!(body(&response)["status"], "failed");
        assert!(!response.has_cookies);
    }
    let response = switch(A, &other, P);
    assert_eq!(response.status, 200);
    assert_eq!(body(&response)["person_guid"], other.as_str());
    assert!(response.headers.contains(&other));
}

#[test]
fn what_cannot_be_done_is_refused_as_c_refuses_it() {
    let dir = from_c();
    let registry = Registry::open(config(dir.path()));
    let text = |query: &str, cookie: &str, status: u16, message: &str| {
        let response = get(&registry, query, cookie);
        assert_eq!(
            (
                response.status,
                response.content_type,
                response.body.as_slice()
            ),
            (status, ContentType::Text, message.as_bytes()),
            "{query}"
        );
    };
    let no_action =
        "Invalid registry request - you need to set an action: hello, access, delete, search";
    text("", "", 400, no_action);
    text("action=zzz", "", 400, no_action);
    text(
        &access("", "http://x", "n"),
        "",
        400,
        "Invalid registry Access request.",
    );
    text(
        "action=delete&machine=m&url=http://x",
        "",
        400,
        "Invalid registry Delete request.",
    );
    text("action=search", "", 400, "Invalid registry Search request.");
    text(
        "action=switch&machine=m&url=http://x",
        "",
        400,
        "Invalid registry Switch request.",
    );
    text(
        &access(A, "ftp://x", "n"),
        P,
        400,
        "Invalid URL given in the request",
    );
    text(
        &format!("action=switch&machine={A}&url=http://x&to={P}"),
        "",
        400,
        "Who are you? Person GUID is missing",
    );

    let failed = |query: &str, cookie: &str, status: u16| {
        let response = get(&registry, query, cookie);
        assert_eq!(response.status, status, "{query}");
        assert_eq!(body(&response)["status"], "failed");
    };
    failed(&access("nope", "http://x", "n"), P, 500);
    failed(&format!("action=search&for={A}"), "", 400);
    failed(&format!("action=search&for={A}"), "junk", 404);
    failed(
        &format!("action=delete&machine={A}&url=http://x&delete_url=*"),
        P,
        400,
    );
    failed(
        &format!("action=delete&machine={A}&url=http://one.example:19999/&delete_url=http://x"),
        "",
        400,
    );

    let query = access(A, "http://x", "n");
    let mut denied = request(&query, P);
    denied.can_access_registry = false;
    assert_eq!(send(&registry, denied).status, 451);
    let mut tracked = request(&query, P);
    tracked.do_not_track = true;
    let response = send(&registry, tracked);
    assert_eq!(response.status, 400);
    assert!(!response.tracking_required && !response.has_cookies);
}

#[test]
fn a_disabled_registry_still_says_hello() {
    let dir = TempDir::new().unwrap();
    let mut config = config(&dir.path().join("sub"));
    config.enabled = false;
    let registry = Registry::open(config);
    assert_eq!(registry.statistics(), None::<Statistics>);

    let response = get(&registry, "action=hello", "");
    assert!(response.dashboard_hit);
    assert_eq!(
        body(&response),
        json!({"action": "hello", "status": "ok", "hostname": "registry-host", "machine_guid": AGENT,
               "agent": {"machine_guid": AGENT, "bearer_protection": false},
               "cloud_status": "available", "cloud_base_url": "https://app.netdata.cloud",
               "registry": "http://registry.example:19999", "anonymous_statistics": false,
               "X-Netdata-Auth": true,
               "nodes": [{"machine_guid": AGENT, "hostname": "registry-host"}]})
    );
    let response = get(&registry, &format!("action=search&for={A}"), "");
    assert_eq!(
        (response.status, body(&response)["status"].clone()),
        (200, json!("disabled"))
    );
    assert!(!dir.path().join("sub").exists());
}

#[test]
fn cleans_names_and_urls() {
    let dir = TempDir::new().unwrap();
    let mut config = config(dir.path());
    config.verify_cookies = false;
    config.max_url_length = 0;
    config.max_name_length = 0;
    let registry = Registry::open(config);
    // both limits are at least 10 bytes; a character is not cut in two
    let query = access(A, "http://é.example/", " \tmy\nnode name\u{e9}");
    let answer = body(&get(&registry, &query, ""));
    assert_eq!(urls(&answer), [row(A, "http://é.", 1, "my node na")]);
    let query = access(A, "h", "123456789é");
    let answer = body(&get(&registry, &query, ""));
    assert_eq!(urls(&answer), [row(A, "h", 1, "123456789")]);
}
