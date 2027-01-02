// SPDX-License-Identifier: GPL-3.0-or-later
//! `Cloud` as the daemon uses it, against a fake Netdata Cloud on the loopback interface.

/// The request to claim, the files of `cloud.d`, and where the settings come from.
mod claim;
/// Claiming from the dashboard.
mod claim_api;
/// What is logged, and how often.
mod log;
/// A message goes out in the session it was made for, or not at all.
mod order;
/// The claim and the connection through a proxy.
mod proxies;
/// HTTP over MQTT: answers, limits, cancelling.
mod queries;
/// When the connection ends or does not come about: what users are told, and when the next attempt is.
mod reconnect;
/// The claim or the settings change while the daemon runs.
mod reload;
/// A session from hello to goodbye, its messages and commands.
mod session;
/// All states of the connection in one walk, with faults in between.
mod states;

/// The fake agent that all of them use.
mod agent;

use nd_cloud::proto::to_json;
use nd_cloud_test::{FakeCloud, Seen, parse_reply};
use nd_test::wait_until_async;
use serde_json::Value;
use uuid::Uuid;

use agent::{Daemon, FakeAgent, config, daemon, prepare, start};

/// A message of the agent as JSON.
fn decode(name: &str, payload: &[u8]) -> Value {
    serde_json::from_str(&to_json(name, payload)).unwrap()
}

/// Claimed, and after the hello.
async fn connected() -> (FakeCloud, Daemon, Uuid) {
    let mut fake = FakeCloud::start().await;
    let mut daemon = daemon(&fake, |_| {});
    let id = daemon.claim_and_run(&fake).await;
    daemon.online(true).await;
    fake.publication("agent-connection").await;
    (fake, daemon, id)
}

/// The next hello or goodbye of the agent.
async fn agent_connection(fake: &mut FakeCloud) -> Value {
    let said = fake.publication("agent-connection").await;
    decode("UpdateAgentConnection", &said)
}

/// The request of a query.
fn get(path: &str) -> String {
    format!("GET {path} HTTP/1.1\r\nHost: x\r\n\r\n")
}

/// The head of the reply to a query, and the HTTP answer.
async fn reply(fake: &mut FakeCloud, id: &str) -> (Value, String) {
    let (head, http) = parse_reply(&fake.publication(id).await);
    (head, String::from_utf8(http).unwrap())
}

/// The next request for `/env`, with which each attempt to connect begins.
async fn env_request(fake: &mut FakeCloud) {
    fake.expect("a request for /env", |seen| {
        matches!(seen, Seen::Env(_)).then_some(())
    })
    .await;
}

/// Queries are answered, and Cloud saw nothing of a session that ends or begins since the last look.
async fn assert_same_session(fake: &mut FakeCloud, daemon: &Daemon, id: Uuid) {
    for query in ["one", "two", "three"] {
        fake.query(id, query, &get("/ok"), 0);
        let code = |reply: &[u8]| Some(parse_reply(reply).0["http-code"].clone());
        assert_eq!(fake.message(query, code).await, 200);
    }
    let seen = fake.drain();
    assert!(seen.is_empty(), "{seen:?}");
    assert!(daemon.cloud.online());
    assert_eq!(daemon.json()["reconnect-count"], 0);
}

/// Waits until the next attempt is about an hour away.
async fn long_delay(daemon: &Daemon) {
    wait_until_async("a long delay", || {
        daemon.json()["last-backoff-value"].as_f64() > Some(3000.0)
    })
    .await;
}

/// How many requests to claim there were since the last look.
fn claims(fake: &mut FakeCloud) -> usize {
    let seen = fake.drain();
    seen.iter()
        .filter(|seen| matches!(seen, Seen::Claim { .. }))
        .count()
}
