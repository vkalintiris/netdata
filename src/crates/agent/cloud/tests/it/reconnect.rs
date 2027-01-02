// SPDX-License-Identifier: GPL-3.0-or-later

use std::time::{Duration, Instant};

use nd_cloud::*;
use nd_cloud_test::{Behavior, FakeCloud, Mqtt, Seen, field_number};
use nd_test::wait_until_async;
use serde_json::{Value, json};

use super::*;

#[tokio::test(flavor = "multi_thread")]
async fn the_server_goes_away() {
    let (mut fake, daemon, _) = connected().await;
    // the backoff was not reset by three acknowledgements: the second attempt waits about 1 s
    fake.drain();
    let started = Instant::now();
    fake.close();
    daemon.reason("disconnected, closed by remote end").await;
    daemon.online(true).await;
    assert!(
        started.elapsed() >= Duration::from_millis(900),
        "{:?}",
        started.elapsed()
    );
    let seen = fake.drain();
    assert!(!seen.iter().any(|s| matches!(s, Seen::Disconnect)));
}

/// The reason shown after the first attempt fails.
async fn fails(change: impl FnOnce(&mut Behavior), reason: &str) {
    let fake = FakeCloud::start().await;
    let mut daemon = daemon(&fake, |c| c.timing.https = Duration::from_secs(1));
    daemon.cloud.claim(&Daemon::request(&fake)).await.unwrap();
    assert!(daemon.cloud.load_claiming_state().await);
    fake.behave(change);
    daemon.run();
    daemon.reason(reason).await;
    assert!(!daemon.cloud.online());
    daemon.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn every_step_can_fail() {
    let text = |s: &str| Some((200, s.to_string()));
    let env = |encoding: &str, capability: &str, auth: &str, transport: &str| {
        let body = json!({"authEndpoint": auth, "encoding": encoding, "capabilities": [capability],
            "backoff": {"base": 2}, "transports": [{"type": transport, "endpoint": "wss://h:1/mqtt"}]});
        Some((200, body.to_string()))
    };
    tokio::join!(
        fails(
            |b| b.env = Some((500, "{}".into())),
            "/env response code is not 200"
        ),
        fails(|b| b.env = text(""), "/env response is empty"),
        fails(
            |b| b.env = Some((0, String::new())),
            "https client read error"
        ),
        fails(
            |b| b.challenge = Some((0, String::new())),
            "https client read error"
        ),
        fails(
            |b| b.password = Some((0, String::new())),
            "https client read error"
        ),
        fails(|b| b.env = text("<html>"), "/env response is not JSON"),
        fails(
            |b| b.env = env("json", "proto", "https://h/", "MQTTv5"),
            "can't connect, old protocol not supported"
        ),
        fails(
            |b| b.env = env("proto", "ctx", "https://h/", "MQTTv5"),
            "can't connect, protocol capability not supported"
        ),
        fails(
            |b| b.env = env("proto", "proto", "://h", "MQTTv5"),
            "can't connect, invalid /env auth url"
        ),
        fails(|b| b.silent_env = true, "https client timeout"),
        fails(
            |b| b.challenge = Some((403, "junk".into())),
            "otp challenge response is not http/200"
        ),
        fails(
            |b| b.challenge = text("{\"challenge\":\"AAAA\"}"),
            "otp challenge response is invalid"
        ),
        fails(
            |b| b.challenge = Some((
                200,
                json!({"challenge": "A".repeat(341) + "=="}).to_string()
            )),
            "otp challenge response is invalid"
        ),
        fails(
            |b| b.password = Some((200, String::new())),
            "otp password response is not http/201"
        ),
        fails(
            |b| b.password = Some((201, String::new())),
            "otp password response is empty"
        ),
        fails(
            |b| b.password = Some((201, "{\"clientID\":1}".into())),
            "otp password response is not JSON"
        ),
        fails(
            |b| b.mqtt = Mqtt::CloseAfterTls,
            "disconnected, closed by remote end"
        ),
        fails(
            |b| b.mqtt = Mqtt::GarbageUpgrade,
            "disconnected, WebSockets protocol error"
        ),
        fails(
            |b| b.mqtt = Mqtt::CloseAfterUpgrade,
            "disconnected, closed by remote end"
        ),
        fails(
            |b| b.mqtt = Mqtt::CloseAfterConnect,
            "disconnected, closed by remote end"
        ),
        fails(
            |b| b.mqtt = Mqtt::GarbageAfterConnect,
            "disconnected, MQTT protocol error"
        ),
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn cloud_asks_to_disconnect_then_bans() {
    let (mut fake, daemon, id) = connected().await;
    fake.command(id, "DisconnectReq", field_number(1, 1));
    let started = Instant::now();
    daemon.reason("disconnected, due to remote request").await;
    let bye = decode(
        "UpdateAgentConnection",
        &fake.publication("agent-connection").await,
    );
    assert_ne!(bye["reachable"], true);
    env_request(&mut fake).await;
    assert!(
        started.elapsed() >= Duration::from_millis(900),
        "{:?}",
        started.elapsed()
    );
    daemon.online(true).await;
    assert_eq!(daemon.json()["reconnect-count"], 1);
    fake.publication("agent-connection").await;

    fake.behave(|b| b.env = Some((500, String::new())));
    fake.command(id, "DisconnectReq", field_number(2, 1));
    daemon.online(false).await;
    assert_eq!(daemon.cloud.status(), CloudStatus::Banned);
    assert_eq!(daemon.cloud.offline_reason(), "banned");
    assert_eq!(daemon.json()["banned-by-cloud"], true);
    let mut wb = nd_text::JsonWriter::new(Default::default());
    daemon.cloud.write_cloud_status(&mut wb, 4_000_000_000);
    let cloud: Value = serde_json::from_slice(&wb.finalize()).unwrap();
    assert_eq!(cloud["cloud"]["status"], "banned");
    assert_eq!(
        cloud["cloud"]["reason"],
        "Agent is banned from Netdata Cloud"
    );
    assert_eq!(cloud["cloud"]["url"], fake.url());
    // it still asks, and a reload lifts the ban
    fake.drain();
    env_request(&mut fake).await;
    fake.behave(|b| b.env = None);
    let message = daemon.cloud.load_claiming_state().await;
    assert!(message);
    assert_ne!(daemon.cloud.status(), CloudStatus::Banned);
}

#[tokio::test(flavor = "multi_thread")]
async fn refusals_dictate_the_wait_and_the_ban() {
    let mut fake = FakeCloud::start().await;
    let mut daemon = daemon(&fake, |_| {});
    daemon.cloud.claim(&Daemon::request(&fake)).await.unwrap();
    daemon.cloud.load_claiming_state().await;
    let refusal = json!({"errorCode": "X", "errorMsgKey": "K", "errorMessage": "M",
                         "errorRetryDelaySeconds": 2});
    fake.behave(|b| b.challenge = Some((400, refusal.to_string())));
    daemon.run();
    fake.expect("challenge", |s| matches!(s, Seen::Challenge).then_some(()))
        .await;
    let started = Instant::now();
    let ban = json!({"errorCode": "X", "errorMsgKey": "K", "errorMessage": "M",
                     "errorNonRetryable": true});
    fake.behave(|b| {
        b.challenge = None;
        b.env = Some((403, ban.to_string()));
    });
    env_request(&mut fake).await;
    assert!(
        started.elapsed() >= Duration::from_millis(1800),
        "{:?}",
        started.elapsed()
    );
    wait_until_async("the ban", || daemon.cloud.status() == CloudStatus::Banned).await;
    daemon.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_delay_that_comes_during_the_goodbye_counts() {
    let (mut fake, mut daemon, id) = connected().await;
    // the second is read while the goodbye for the first is on its way
    fake.command(id, "DisconnectReq", vec![]);
    fake.command(id, "DisconnectReq", field_number(1, 3600));
    fake.expect("the end", |s| matches!(s, Seen::Closed).then_some(()))
        .await;
    long_delay(&daemon).await;
    daemon.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_server_that_never_answers_does_not_hold_up_stop_or_reclaim() {
    let mut fake = FakeCloud::start().await;
    let mut daemon = daemon(&fake, |c| c.timing.https = Duration::from_secs(600));
    fake.behave(|b| b.silent_env = true);
    daemon.claim_and_run(&fake).await;
    env_request(&mut fake).await;
    fake.behave(|b| {
        b.silent_env = false;
        b.mqtt = Mqtt::Silent;
    });
    let second = daemon.cloud.claim(&Daemon::request(&fake)).await.unwrap();
    daemon.cloud.load_claiming_state().await;
    fake.expect("CONNECT", |s| match s {
        Seen::Connect { client_id, .. } => (client_id == second.to_string()).then_some(()),
        _ => None,
    })
    .await;
    daemon.stop().await;
}
