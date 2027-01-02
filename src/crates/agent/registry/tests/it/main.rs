// SPDX-License-Identifier: GPL-3.0-or-later
//! The registry against what the C agent answers and writes.
//!
//! `tests/fixtures/` holds the two files a C daemon wrote (`[registry] registry save db every new entries = 4`)
//! after a browser visited two machines under a few URLs, deleted one and renamed another; the person GUID was
//! replaced by an invented one. The expected answers are those of a C daemon that loaded these files. The
//! `Set-Cookie` lines are those of `registry_set_cookie()`.

mod files;
mod requests;

use std::fs;
use std::path::Path;

use nd_registry::{Config, ContentType, Hello, Node, Registry, Request, Response};
use serde_json::Value;
use tempfile::TempDir;

const P: &str = "cccccccc-0000-4000-8000-0000000000c1";
const A: &str = "aaaaaaaa-1111-4222-8333-000000000001";
const B: &str = "bbbbbbbb-1111-4222-8333-000000000002";
const DUMMY: &str = "11111111-2222-3333-4444-555555555555";
const AGENT: &str = "dddddddd-1111-4222-8333-000000000004";
const NOW: i64 = 1_798_570_000;

fn config(dir: &Path) -> Config {
    let mut config = Config::new(dir);
    config.enabled = true;
    config.announce = "http://registry.example:19999".into();
    config
}

/// A directory with the files of the C daemon.
fn from_c() -> TempDir {
    let dir = TempDir::new().unwrap();
    let files: [(&str, &[u8]); 2] = [
        ("registry.db", include_bytes!("../fixtures/registry.db")),
        (
            "registry-log.db",
            include_bytes!("../fixtures/registry-log.db"),
        ),
    ];
    for (name, content) in files {
        fs::write(dir.path().join(name), content).unwrap();
    }
    dir
}

fn node() -> Node {
    Node {
        machine_guid: AGENT.into(),
        node_id: None,
        hostname: "registry-host".into(),
    }
}

fn request<'a>(query: &'a str, cookie: &'a str) -> Request<'a> {
    Request {
        query,
        cookie,
        can_access_dashboard: true,
        can_access_registry: true,
        now: NOW,
        ..Request::default()
    }
}

fn send(registry: &Registry, request: Request<'_>) -> Response {
    registry.handle(&request, &node(), || Hello {
        agent_machine_guid: AGENT.into(),
        cloud_status: "available",
        cloud_base_url: "https://app.netdata.cloud".into(),
        nodes: vec![node()],
        ..Hello::default()
    })
}

fn get(registry: &Registry, query: &str, cookie: &str) -> Response {
    send(registry, request(query, cookie))
}

fn body(response: &Response) -> Value {
    assert_eq!(response.content_type, ContentType::Json);
    serde_json::from_slice(&response.body).unwrap()
}

fn access(machine: &str, url: &str, name: &str) -> String {
    format!("action=access&machine={machine}&url={url}&name={name}")
}

/// The URL entries in any order, without the time.
fn urls(answer: &Value) -> Vec<String> {
    let mut urls: Vec<String> = answer["urls"]
        .as_array()
        .unwrap()
        .iter()
        .map(|u| format!("{} {} {} {}", u[0], u[1], u[3], u[4]))
        .collect();
    urls.sort();
    urls
}

fn row(machine: &str, url: &str, usages: u32, name: &str) -> String {
    format!("\"{machine}\" \"{url}\" {usages} \"{name}\"")
}
