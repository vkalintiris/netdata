// SPDX-License-Identifier: GPL-3.0-or-later

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use nd_cloud::*;
use nd_cloud_test::{FakeCloud, Mqtt, field_text, parse_reply};
use nd_test::{wait_until, wait_until_async};
use serde_json::json;

use super::*;

#[tokio::test(flavor = "multi_thread")]
async fn a_query_is_answered_with_its_id_and_times() {
    let (mut fake, _daemon, id) = connected().await;

    fake.query(id, "one", &get("/ok"), 0);
    let (head, rest) = reply(&mut fake, "one").await;
    assert_eq!(head["type"], "http");
    assert_eq!(head["msg-id"], "one");
    assert_eq!(head["version"], 2);
    assert_eq!(head["http-code"], 200);
    assert!(head["t-exec"].is_u64() && head["t-rx"].is_u64() && head["connect"].is_u64());
    assert_eq!(rest, "HTTP/1.1 200 OK\r\n\r\n/ok");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_running_query_can_be_cancelled_and_a_waiting_one_be_too_late() {
    let (mut fake, daemon, id) = connected().await;
    // for the only worker
    fake.query(id, "slow", &get("/sleep/30000"), 0);
    fake.query(id, "late", &get("/ok"), 50);
    fake.query(id, "waits", &get("/ok"), 0);

    // once all three are there, the time of the late one passes
    wait_until_async("the queries", || {
        daemon.json()["received-app-layer-msgs"] == 3
    })
    .await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    fake.command(id, "CancelPendingRequest", field_text(1, "slow"));
    let (head, _) = reply(&mut fake, "slow").await;
    assert_eq!(head["http-code"], 499);
    // the two that waited, in either order
    let (late, _) = fake.message("late", |reply| Some(parse_reply(reply))).await;
    assert_eq!(
        (&late["http-code"], &late["error-code"]),
        (&json!(503), &json!(6))
    );
    assert_eq!(
        late["error-description"],
        "Timeout sending binpacked message"
    );
    assert_eq!(late.get("t-exec"), None);
    let (waited, _) = fake
        .message("waits", |reply| Some(parse_reply(reply)))
        .await;
    assert_eq!(waited["http-code"], 200);
}

#[tokio::test(flavor = "multi_thread")]
async fn what_cloud_sends_wrong_gets_no_reply_and_breaks_nothing() {
    let (mut fake, daemon, id) = connected().await;
    fake.command(id, "cmd", b"garbage".to_vec());
    fake.command(id, "cmd", b"{}\r\n\r\nGET / HTTP/1.1\r\n\r\n".to_vec());
    fake.command(id, "CancelPendingRequest", field_text(1, "unknown"));
    fake.command(id, "DisconnectReq", vec![0xff; 3]);
    fake.query(id, "panic", &get("/panic"), 0);
    assert_eq!(reply(&mut fake, "panic").await.0["http-code"], 500);
    fake.query(id, "after", &get("/ok"), 0);
    assert_eq!(reply(&mut fake, "after").await.0["http-code"], 200);
    assert!(daemon.cloud.online());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_reply_over_the_server_limit_becomes_413() {
    let mut fake = FakeCloud::start().await;
    fake.behave(|b| b.mqtt = Mqtt::SmallPackets);
    let mut daemon = daemon(&fake, |_| {});
    let id = daemon.claim_and_run(&fake).await;
    daemon.online(true).await;
    fake.query(id, "big", &get("/big"), 0);
    let (head, rest) = reply(&mut fake, "big").await;
    assert_eq!(
        (head["http-code"].as_u64(), head["error-code"].as_u64()),
        (Some(413), Some(4))
    );
    assert!(rest.is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_burst_of_queries_is_answered_whole() {
    let (mut fake, _daemon, id) = connected().await;
    // all of them wait behind this one for the only worker
    fake.query(id, "first", &get("/sleep/300"), 0);
    for n in 0..3000 {
        fake.query(id, &format!("burst{n}"), &get("/ok"), 60_000);
    }
    for n in 0..3000 {
        let (head, _) = reply(&mut fake, &format!("burst{n}")).await;
        assert_eq!(head["http-code"], 200, "{n}");
    }
}

/// Runs until cancelled, and says so.
#[derive(Default)]
struct Endless {
    started: AtomicBool,
    cancelled: AtomicBool,
}

impl QueryExecutor for Endless {
    fn execute(&self, _request: &[u8], control: &QueryControl) -> HttpReply {
        self.started.store(true, Ordering::Relaxed);
        wait_until("the cancellation", || control.cancelled());
        self.cancelled.store(true, Ordering::Relaxed);
        HttpReply::default()
    }
}

async fn set(what: &str, flag: &AtomicBool) {
    wait_until_async(what, || flag.load(Ordering::Relaxed)).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn stop_while_offline_cancels_the_running_queries() {
    let fake = FakeCloud::start().await;
    let dir = tempfile::tempdir().unwrap();
    prepare(dir.path(), &fake);
    let agent = Arc::new(FakeAgent::default());
    let executor = Arc::new(Endless::default());
    let (cloud, commands) = Cloud::new(config(dir.path(), &fake), agent.clone(), executor.clone());
    let mut daemon = Daemon {
        cloud,
        commands,
        agent,
        dir,
        task: None,
    };
    let id = daemon.claim_and_run(&fake).await;
    daemon.online(true).await;
    fake.query(id, "endless", &get("/"), 0);
    set("the start of the query", &executor.started).await;
    fake.behave(|b| b.env = Some((500, String::new())));
    fake.close();
    daemon.online(false).await;
    daemon.stop().await;
    set("its end", &executor.cancelled).await;
}
