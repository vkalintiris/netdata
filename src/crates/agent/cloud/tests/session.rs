// SPDX-License-Identifier: GPL-3.0-or-later
//! The connection against a fake Cloud: the session, messages, queries, disconnects.

mod common;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use common::*;
use nd_cloud::proto::{Topic, to_json};
use nd_cloud::*;
use serde_json::{Value, json};
use uuid::Uuid;

fn decode(name: &str, payload: &[u8]) -> Value {
    serde_json::from_str(&to_json(name, payload)).unwrap()
}

async fn connected() -> (FakeCloud, Daemon, Uuid) {
    let mut fake = FakeCloud::start().await;
    let mut daemon = daemon(&fake, |_| {});
    let id = daemon.claim_and_run(&fake).await;
    daemon.online(true).await;
    fake.publication("agent-connection").await;
    (fake, daemon, id)
}

fn command(fake: &FakeCloud, id: Uuid, name: &str, payload: Vec<u8>) {
    let name = if name == "cmd" {
        topic("inbox-cmd", id)
    } else {
        format!("{}/{name}", topic("inbox-cmd-v1", id))
    };
    // the last segment names the message
    let name = name.replace("inbox-cmd/", "").replace("/inbox-cmd", "/cmd");
    fake.order(Order::Publish(name, payload));
}

fn query(fake: &FakeCloud, id: Uuid, msg_id: &str, path: &str, timeout_ms: u64) {
    let head = json!({"type": "http", "msg-id": msg_id, "version": 2, "timeout": timeout_ms,
                      "callback-topic": format!("/replies/{msg_id}")});
    let payload = format!("{head}\r\n\r\nGET {path} HTTP/1.1\r\nHost: x\r\n\r\n");
    command(fake, id, "cmd", payload.into_bytes());
}

async fn reply(fake: &mut FakeCloud, msg_id: &str) -> (Value, String) {
    let payload = fake.publication(msg_id).await;
    let text = String::from_utf8(payload).unwrap();
    match text.split_once("\r\n\r\n") {
        Some((head, rest)) => (serde_json::from_str(head).unwrap(), rest.to_string()),
        None => (serde_json::from_str(&text).unwrap(), String::new()),
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn session_from_claim_to_goodbye() {
    let mut fake = FakeCloud::start().await;
    let mut daemon = daemon(&fake, |_| {});
    let id = daemon.claim_and_run(&fake).await;
    assert_eq!(*daemon.agent.claim_ids.lock().unwrap(), [Some(id)]);

    let path = fake
        .expect("/env", |s| match s {
            Seen::Env(path) => Some(path),
            _ => None,
        })
        .await;
    assert_eq!(
        path,
        format!("/api/v1/env?v=2.1.0&cap=proto,ctx&claim_id={id}")
    );
    let body = fake
        .expect("password", |s| match s {
            Seen::Password(body) => Some(body),
            _ => None,
        })
        .await;
    assert_eq!(body["agent_version"], "v2.1.0");
    let (client_id, username, password, will_topic, will) = fake
        .expect("CONNECT", |s| match s {
            Seen::Connect {
                client_id,
                username,
                password,
                will_topic,
                will,
            } => Some((client_id, username, password, will_topic, will)),
            _ => None,
        })
        .await;
    assert_eq!(
        (client_id.as_str(), username.as_str(), password.as_str()),
        (id.to_string().as_str(), "user", "pass")
    );
    assert_eq!(will_topic, topic("agent-connection", id));
    let will = decode("UpdateAgentConnection", &will);
    assert_eq!(will["claimId"], id.to_string());
    assert_eq!(will["updateSource"], "CONNECTION_UPDATE_SOURCE_LWT");

    for name in ["inbox-cmd", "inbox-cmd-v1"] {
        let got = fake
            .expect("SUBSCRIBE", |s| match s {
                Seen::Subscribe(t) => Some(t),
                _ => None,
            })
            .await;
        assert_eq!(got, topic(name, id));
    }
    let hello = decode(
        "UpdateAgentConnection",
        &fake.publication("agent-connection").await,
    );
    assert_eq!(hello["reachable"], true);
    assert_eq!(hello["claimId"], id.to_string());
    assert_eq!(hello["sessionId"], will["sessionId"]);
    let capabilities = hello["capabilities"].as_array().unwrap();
    // as a C Agent sent them to this fake Cloud (at 5e09cda807), with ML and health on
    let got: Vec<(&str, u64, bool)> = capabilities
        .iter()
        .map(|c| {
            (
                c["name"].as_str().unwrap(),
                c["version"].as_u64().unwrap(),
                c["enabled"] == true,
            )
        })
        .collect();
    assert_eq!(
        got,
        [
            ("json", 2, false),
            ("proto", 1, true),
            ("ml", 1, true),
            ("mc", 1, true),
            ("ctx", 1, true),
            ("funcs", 1, true),
            ("http_api_v2", 7, true),
            ("health", 2, true),
            ("req_cancel", 1, true),
            ("dyncfg", 2, true),
        ]
    );

    daemon.online(true).await;
    assert_eq!(daemon.cloud.status(), CloudStatus::Online);
    let state = daemon.json();
    assert_eq!(state["online"], true);
    assert_eq!(state["claimed-id"], id.to_string());
    assert_eq!(state["aclk_proxy"], "none");
    assert_eq!(state["node-instances"][0]["claimed_id"], id.to_string());
    assert_eq!(
        state["node-instances"][1]["alert-sync-status"]["alert-version"],
        5
    );
    assert_eq!(state["next-connection-attempt-utc"], Value::Null);
    // the members of `aclk-state json` of that C Agent
    let members: Vec<&str> = "aclk-available aclk-version protocols-supported agent-claimed \
        claimed-id cloud-url aclk_proxy publish_latency_us online used-cloud-protocol mqtt-version \
        received-app-layer-msgs received-mqtt-pubacks pending-mqtt-pubacks \
        timed-out-mqtt-pubacks-since-start server-receive-maximum reconnect-count \
        last-connect-time-utc last-connect-time-puback-utc last-disconnect-time-utc \
        next-connection-attempt-utc last-backoff-value banned-by-cloud node-instances"
        .split_whitespace()
        .collect();
    let mut got: Vec<&str> = state
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    let mut members = members;
    got.sort_unstable();
    members.sort_unstable();
    assert_eq!(got, members);
    let text = daemon.cloud.state_text();
    for label in [
        "MQTT Version: 5",
        "Claimed: Yes",
        "Cloud URL: ",
        "ACLK Proxy: none",
        "Publish Latency: ",
        "Online: Yes",
        "Reconnect count: 0",
        "Banned By Cloud: No",
        "Last Connection Time: ",
        "Received Cloud MQTT Messages: ",
        "PUBACKs): ",
        "Pending PUBACKS: ",
        "Server Receive Maximum: ",
        "> Node Instance for mGUID: \"guid-me\" hostname \"me\"",
        "\tNode ID: ",
        "\tStreaming Hops: 0",
        "\tRelationship: self",
        "\tAlert Streaming Status:",
        "\t\tAlert snapshot count: 4",
    ] {
        assert!(text.contains(label), "{label:?} in {text}");
    }
    assert!(
        text.starts_with("ACLK Available: Yes\nACLK Version: 2\n"),
        "{text}"
    );
    assert!(text.contains(&format!("Claimed Id: {id}\n")), "{text}");
    assert!(
        text.contains("\n\tStreaming Connection Live: false"),
        "{text}"
    );

    // outgoing messages go to their topics, under the current claim
    let node_id = Uuid::new_v4();
    daemon
        .cloud
        .send(Outbound::NodeConnection {
            node_id,
            live: true,
            queryable: true,
            hops: 0,
            capabilities: NodeCapabilities::default(),
        })
        .unwrap();
    let sent = fake.publication("node-instance-connection").await;
    let sent = decode("UpdateNodeInstanceConnection", &sent);
    assert_eq!(sent["nodeId"], node_id.to_string());
    assert_eq!(sent["claimId"], id.to_string());
    assert!(daemon.cloud.has_topic(Topic::NodeInstanceManifest));

    // commands of Cloud
    let mut start = field_text(1, "node");
    start.extend(field_number(5, 7));
    command(&fake, id, "StartAlarmStreaming", start);
    command(&fake, id, "StreamChartsAndDimensions", vec![]);
    command(&fake, id, "SomethingNew", vec![1, 2, 3]);
    command(&fake, id, "StopStreamingContexts", field_text(2, "node"));
    command(&fake, id, "SendAlarmSnapshot", field_text(1, "node"));
    command(&fake, id, "ContextsCheckpoint", field_text(2, "node"));
    command(&fake, id, "StopStreamingContexts", field_text(2, "node"));
    command(&fake, id, "SendNodeInstances", vec![0xff; 40]);
    let mut got = Vec::new();
    for _ in 0..5 {
        got.push(
            tokio::time::timeout(WAIT, daemon.commands.recv())
                .await
                .unwrap()
                .unwrap(),
        );
    }
    assert!(
        matches!(&got[0], Inbound::StartAlarmStreaming(m) if m.node_id == "node" && m.version == 7)
    );
    assert!(matches!(&got[1], Inbound::SendAlarmCheckpoint(m) if m.version == 0));
    assert!(matches!(&got[2], Inbound::ContextsCheckpoint(_)));
    // ignored until a checkpoint arrived
    assert!(matches!(&got[3], Inbound::StopStreamingContexts(_)));
    assert!(matches!(&got[4], Inbound::SendNodeInstances));

    fake.drain();
    daemon.stop().await;
    let bye = decode(
        "UpdateAgentConnection",
        &fake.publication("agent-connection").await,
    );
    assert_ne!(bye["reachable"], true);
    fake.expect("DISCONNECT", |s| {
        matches!(s, Seen::Disconnect).then_some(())
    })
    .await;
    assert!(!daemon.cloud.online());
    assert_eq!(daemon.cloud.status(), CloudStatus::Offline);
    assert!(matches!(
        daemon.cloud.send(Outbound::NodeCollectors {
            node_id,
            collectors: &[]
        }),
        Err(SendError::Offline)
    ));
    let state = daemon.json();
    assert_eq!(state["pending-mqtt-pubacks"], 0);
    assert!(state["last-disconnect-time-utc"].is_string());
}

#[tokio::test(flavor = "multi_thread")]
async fn queries() {
    let (mut fake, daemon, id) = connected().await;

    query(&fake, id, "one", "/ok", 0);
    let (head, rest) = reply(&mut fake, "one").await;
    assert_eq!(head["type"], "http");
    assert_eq!(head["msg-id"], "one");
    assert_eq!(head["version"], 2);
    assert_eq!(head["http-code"], 200);
    assert!(head["t-exec"].is_u64() && head["t-rx"].is_u64() && head["connect"].is_u64());
    assert_eq!(rest, "HTTP/1.1 200 OK\r\n\r\n/ok");

    // one worker
    query(&fake, id, "slow", "/sleep/30000", 0);
    query(&fake, id, "late", "/ok", 50);
    query(&fake, id, "waits", "/ok", 0);

    // once all four are there, the time of the late one passes
    let arrived = async {
        while daemon.json()["received-app-layer-msgs"] != 4 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    };
    tokio::time::timeout(WAIT, arrived).await.unwrap();
    tokio::time::sleep(Duration::from_millis(100)).await;
    command(&fake, id, "CancelPendingRequest", field_text(1, "slow"));
    let (head, _) = reply(&mut fake, "slow").await;
    assert_eq!(head["http-code"], 499);
    // the two that waited, in either order
    let mut codes = std::collections::HashMap::new();
    while codes.len() < 2 {
        let (topic, payload) = fake
            .expect("a queued reply", |s| match s {
                Seen::Publish { topic, payload } => Some((topic, payload)),
                _ => None,
            })
            .await;
        let text = String::from_utf8_lossy(&payload);
        let head = text.split("\r\n\r\n").next().unwrap();
        let head: Value = serde_json::from_str(head).unwrap();
        codes.insert(
            topic,
            (
                head["http-code"].as_u64(),
                head["error-code"].as_u64(),
                head["error-description"].clone(),
                head.get("t-exec").is_some(),
            ),
        );
    }
    let text = json!("Timeout sending binpacked message");
    assert_eq!(codes["/replies/late"], (Some(503), Some(6), text, false));
    assert_eq!(codes["/replies/waits"].0, Some(200));

    // nothing Cloud sends wrong gets a reply or breaks the session
    command(&fake, id, "cmd", b"garbage".to_vec());
    command(
        &fake,
        id,
        "cmd",
        b"{}\r\n\r\nGET / HTTP/1.1\r\n\r\n".to_vec(),
    );
    command(&fake, id, "CancelPendingRequest", field_text(1, "unknown"));
    command(&fake, id, "DisconnectReq", vec![0xff; 3]);
    query(&fake, id, "panic", "/panic", 0);
    assert_eq!(reply(&mut fake, "panic").await.0["http-code"], 500);
    query(&fake, id, "after", "/ok", 0);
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
    query(&fake, id, "big", "/big", 0);
    let (head, rest) = reply(&mut fake, "big").await;
    assert_eq!(
        (head["http-code"].as_u64(), head["error-code"].as_u64()),
        (Some(413), Some(4))
    );
    assert!(rest.is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn cloud_asks_to_disconnect_then_bans() {
    let (mut fake, daemon, id) = connected().await;
    command(&fake, id, "DisconnectReq", field_number(1, 1));
    let started = Instant::now();
    daemon.reason("disconnected, due to remote request").await;
    let bye = decode(
        "UpdateAgentConnection",
        &fake.publication("agent-connection").await,
    );
    assert_ne!(bye["reachable"], true);
    fake.expect("Env", |s| matches!(s, Seen::Env(_)).then_some(()))
        .await;
    assert!(
        started.elapsed() >= Duration::from_millis(900),
        "{:?}",
        started.elapsed()
    );
    daemon.online(true).await;
    assert_eq!(daemon.json()["reconnect-count"], 1);
    fake.publication("agent-connection").await;

    fake.behave(|b| b.env = Some((500, String::new())));
    command(&fake, id, "DisconnectReq", field_number(2, 1));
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
    fake.expect("Env", |s| matches!(s, Seen::Env(_)).then_some(()))
        .await;
    fake.behave(|b| b.env = None);
    let message = daemon.cloud.load_claiming_state().await;
    assert!(message);
    assert_ne!(daemon.cloud.status(), CloudStatus::Banned);
}

#[tokio::test(flavor = "multi_thread")]
async fn reload_and_claiming_again() {
    let (mut fake, mut daemon, first) = connected().await;
    *daemon.agent.node_id.lock().unwrap() = Some(Uuid::new_v4());

    // a reload that changes nothing leaves the session alone, and does not wait for another
    fake.drain();
    let started = Instant::now();
    let message = daemon.cloud.reload_claiming_state().await;
    assert_eq!(
        message,
        "Netdata Agent is claimed to Netdata Cloud and is currently online."
    );
    assert!(started.elapsed() < Duration::from_secs(5));
    tokio::time::sleep(Duration::from_millis(300)).await;
    let seen = fake.drain();
    assert!(seen.is_empty(), "{seen:?}");
    assert_eq!(daemon.json()["reconnect-count"], 0);

    // another URL for the same claim is a change
    let conf = daemon.dir.path().join("lib/cloud.d/cloud.conf");
    let text = std::fs::read_to_string(&conf).unwrap();
    std::fs::write(&conf, text.replace("127.0.0.1", "localhost")).unwrap();
    daemon.cloud.reload_claiming_state().await;
    let bye = decode(
        "UpdateAgentConnection",
        &fake.publication("agent-connection").await,
    );
    assert_ne!(bye["reachable"], true);
    fake.publication("agent-connection").await;
    assert_eq!(daemon.json()["reconnect-count"], 1);

    // to another space: the goodbye names the old claim, the hello the new one
    let second = daemon.cloud.claim(&Daemon::request(&fake)).await.unwrap();
    assert_ne!(first, second);
    fake.drain();
    daemon.cloud.reload_claiming_state().await;
    let bye = decode(
        "UpdateAgentConnection",
        &fake.publication("agent-connection").await,
    );
    assert_eq!(bye["claimId"], first.to_string());
    let hello = fake
        .expect("hello", |s| match s {
            Seen::Publish { topic: t, payload } if t == topic("agent-connection", second) => {
                Some(payload)
            }
            _ => None,
        })
        .await;
    assert_eq!(
        decode("UpdateAgentConnection", &hello)["claimId"],
        second.to_string()
    );
    assert_eq!(daemon.cloud.claim_id(), Some(second));
    daemon.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_server_goes_away() {
    let (mut fake, daemon, _) = connected().await;
    // the backoff was not reset by three acknowledgements: the second attempt waits about 1 s
    fake.drain();
    let started = Instant::now();
    fake.order(Order::Close);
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
        fails(|b| b.slow_env = true, "https client timeout"),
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
async fn a_server_that_never_answers_does_not_hold_up_stop_or_reclaim() {
    let mut fake = FakeCloud::start().await;
    let mut daemon = daemon(&fake, |c| c.timing.https = Duration::from_secs(600));
    fake.behave(|b| b.slow_env = true);
    daemon.claim_and_run(&fake).await;
    fake.expect("Env", |s| matches!(s, Seen::Env(_)).then_some(()))
        .await;
    fake.behave(|b| {
        b.slow_env = false;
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
    fake.expect("Env", |s| matches!(s, Seen::Env(_)).then_some(()))
        .await;
    assert!(
        started.elapsed() >= Duration::from_millis(1800),
        "{:?}",
        started.elapsed()
    );
    let banned = async {
        while daemon.cloud.status() != CloudStatus::Banned {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    };
    tokio::time::timeout(WAIT, banned).await.unwrap();
    daemon.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn unclaimed_and_unreachable() {
    let fake = FakeCloud::start().await;
    let mut idle = daemon(&fake, |_| {});
    assert!(!idle.cloud.load_claiming_state().await);
    idle.run();
    assert_eq!(idle.cloud.status(), CloudStatus::Available);
    assert_eq!(idle.cloud.claim_failure(), "Agent is not claimed yet");
    let text = idle.cloud.state_text();
    assert!(text.contains("Claimed: No\nOnline: No\n"), "{text}");
    assert_eq!(idle.json()["claimed-id"], Value::Null);
    // a parent's claim makes the node indirectly connected
    *idle.agent.parent.lock().unwrap() = Parent {
        claim_id: Some(Uuid::new_v4()),
        indirect: true,
    };
    assert_eq!(idle.cloud.status(), CloudStatus::Indirect);
    idle.stop().await;

    // claimed, then nobody listens
    let mut lost = daemon(&fake, |_| {});
    lost.cloud.claim(&Daemon::request(&fake)).await.unwrap();
    lost.cloud.load_claiming_state().await;
    lost.cloud.set_conf_value("url", "https://127.0.0.1:1");
    lost.run();
    lost.reason("connection refused").await;
    lost.cloud.set_conf_value("url", "https://127.0.0.1:1:x:");
    lost.reason("configuration error, invalid cloud url").await;
    lost.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn claim_and_connection_go_through_the_proxy() {
    let (port, heads) = proxy().await;
    let mut fake = FakeCloud::start().await;
    let proxied = format!("http://bob:secret@127.0.0.1:{port}");
    let mut daemon = daemon(&fake, |c| c.proxy = Some(proxied.clone()));
    let mut request = Daemon::request(&fake);
    request.proxy = proxied.clone();
    daemon.cloud.claim(&request).await.unwrap();
    daemon.cloud.load_claiming_state().await;
    daemon.run();
    daemon.online(true).await;
    fake.publication("agent-connection").await;

    // the claim, /env, challenge, password and MQTT
    let heads = heads.lock().unwrap().clone();
    assert_eq!(heads.len(), 5, "{heads:?}");
    let target = format!("CONNECT 127.0.0.1:{}", fake.port);
    for head in &heads {
        assert!(head.starts_with(&target), "{head}");
        let head = head.to_ascii_lowercase();
        assert!(head.contains("proxy-authorization: basic"), "{head}");
    }
    assert_eq!(daemon.cloud.proxy_label(), "HTTP");
    assert!(!daemon.cloud.state_text().contains("secret"));
    assert!(!daemon.cloud.state_json().contains("secret"));
    daemon.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_proxy_of_a_claim_is_used_at_once() {
    let (port, heads) = proxy().await;
    let mut fake = FakeCloud::start().await;
    let mut daemon = daemon(&fake, |c| c.proxy = None);
    // it was asked for before there is a claim
    assert_eq!(daemon.cloud.proxy_label(), "none");
    let conf = format!(
        "[global]\n url = {}\n token = t\n proxy = http://127.0.0.1:{port}\n",
        fake.url()
    );
    std::fs::write(daemon.dir.path().join("etc/claim.conf"), conf).unwrap();
    assert!(daemon.cloud.load_claiming_state().await);
    daemon.run();
    daemon.online(true).await;
    fake.publication("agent-connection").await;
    assert_eq!(heads.lock().unwrap().len(), 5);
    assert_eq!(daemon.cloud.proxy_label(), "HTTP");

    // without it after a reload
    *daemon.agent.node_id.lock().unwrap() = Some(Uuid::new_v4());
    let conf = daemon.dir.path().join("lib/cloud.d/cloud.conf");
    let text = std::fs::read_to_string(&conf).unwrap();
    let without = text.replace(&format!("http://127.0.0.1:{port}"), "none");
    std::fs::write(&conf, without).unwrap();
    let said = daemon.cloud.reload_claiming_state().await;
    assert!(said.contains("currently online"), "{said}");
    assert_eq!(heads.lock().unwrap().len(), 5);
    assert_eq!(daemon.json()["reconnect-count"], 1);
    assert_eq!(daemon.cloud.proxy_label(), "none");
    daemon.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn after_unclaiming_everybody_says_so() {
    let (_fake, mut daemon, _) = connected().await;
    let cloud_dir = daemon.dir.path().join("lib/cloud.d");
    std::fs::remove_file(cloud_dir.join("cloud.conf")).unwrap();
    std::fs::remove_file(cloud_dir.join("claimed_id")).unwrap();
    let said = daemon.cloud.reload_claiming_state().await;
    assert_eq!(
        said,
        "Netdata Agent is not claimed to Netdata Cloud: Agent is not claimed yet"
    );
    assert_eq!(daemon.cloud.status(), CloudStatus::Available);
    let state = daemon.json();
    assert_eq!(state["agent-claimed"], false, "{state}");
    assert_eq!(state["online"], false, "{state}");
    daemon.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn commands_over_the_queue_are_dropped_and_the_session_stays() {
    let mut fake = FakeCloud::start().await;
    let mut daemon = daemon(&fake, |c| c.inbound_limit = std::mem::size_of::<Inbound>());
    let id = daemon.claim_and_run(&fake).await;
    daemon.online(true).await;
    for _ in 0..50 {
        command(&fake, id, "SendNodeInstances", vec![]);
    }
    query(&fake, id, "after", "/ok", 0);
    reply(&mut fake, "after").await;
    assert_eq!(
        daemon.commands.recv().await,
        Some(Inbound::SendNodeInstances)
    );
    assert!(daemon.commands.try_recv().is_err());
    assert!(daemon.cloud.online());
    daemon.stop().await;
}

async fn env_request(fake: &mut FakeCloud) {
    fake.expect("Env", |s| matches!(s, Seen::Env(_)).then_some(()))
        .await;
}

/// That the attempt which Cloud sees now, and does not answer, did not wait. The connection itself says how long it had
/// to, so a slow machine changes nothing.
fn assert_no_delay(daemon: &Daemon) {
    let state = daemon.json();
    assert!(state["next-connection-attempt-utc"].is_string(), "{state}");
    assert_eq!(state["last-backoff-value"], Value::Null, "{state}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_new_claim_during_an_attempt_starts_again_at_once() {
    let mut fake = FakeCloud::start().await;
    let mut daemon = daemon(&fake, |c| c.timing.https = Duration::from_secs(600));
    // the attempt that is interrupted had a delay, so that the next one would have a longer one
    fake.behave(|b| b.env = Some((500, String::new())));
    daemon.claim_and_run(&fake).await;
    env_request(&mut fake).await;
    fake.behave(|b| b.slow_env = true);
    env_request(&mut fake).await;
    let backoff = daemon.json()["last-backoff-value"].as_f64();
    assert!(backoff.is_some_and(|s| s >= 1.0), "{backoff:?}");

    let second = daemon.cloud.claim(&Daemon::request(&fake)).await.unwrap();
    daemon.cloud.load_claiming_state().await;
    fake.expect("Env of the new claim", |s| match s {
        Seen::Env(path) => path.contains(&second.to_string()).then_some(()),
        _ => None,
    })
    .await;
    assert_no_delay(&daemon);
    daemon.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_reload_ends_the_wait_for_the_next_attempt() {
    let mut fake = FakeCloud::start().await;
    let mut daemon = daemon(&fake, |c| c.timing.https = Duration::from_secs(600));
    // the attempt fails, and only the reload can end the wait for the next one within this test
    let env = json!({"authEndpoint": "https://h/", "encoding": "json", "capabilities": [],
        "backoff": {"base": 2, "minSeconds": 600},
        "transports": [{"type": "MQTTv5", "endpoint": "wss://h:1/mqtt"}]});
    fake.behave(|b| b.env = Some((200, env.to_string())));
    daemon.claim_and_run(&fake).await;
    env_request(&mut fake).await;
    let waits = async {
        while daemon.json()["last-backoff-value"].as_f64() != Some(600.0) {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    };
    tokio::time::timeout(WAIT, waits).await.unwrap();
    fake.behave(|b| b.slow_env = true);
    daemon.cloud.load_claiming_state().await;
    env_request(&mut fake).await;
    assert_no_delay(&daemon);
    daemon.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_reload_that_changes_nothing_leaves_an_attempt_alone() {
    let mut fake = FakeCloud::start().await;
    let mut daemon = daemon(&fake, |c| c.timing.https = Duration::from_secs(600));
    fake.behave(|b| b.slow_env = true);
    daemon.claim_and_run(&fake).await;
    env_request(&mut fake).await;
    daemon.cloud.load_claiming_state().await;
    tokio::time::sleep(Duration::from_millis(2500)).await;
    let seen = fake.drain();
    assert!(seen.is_empty(), "{seen:?}");
    daemon.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn an_unreadable_cloud_conf_on_reload_keeps_the_old_values() {
    let (mut fake, daemon, id) = connected().await;
    let conf = daemon.dir.path().join("lib/cloud.d/cloud.conf");
    std::fs::remove_file(&conf).unwrap();
    // unreadable for root too
    std::fs::create_dir(&conf).unwrap();
    fake.drain();
    assert!(daemon.cloud.load_claiming_state().await);
    assert_eq!(daemon.cloud.url(), fake.url());
    assert_eq!(daemon.cloud.claim_id(), Some(id));
    tokio::time::sleep(Duration::from_millis(300)).await;
    let seen = fake.drain();
    assert!(seen.is_empty(), "{seen:?}");
    assert!(daemon.cloud.online());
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
        let patience = Instant::now() + Duration::from_secs(10);
        while Instant::now() < patience && !control.cancelled() {
            std::thread::sleep(Duration::from_millis(5));
        }
        self.cancelled.store(control.cancelled(), Ordering::Relaxed);
        HttpReply::default()
    }
}

async fn set(flag: &AtomicBool) -> bool {
    let wait = async {
        while !flag.load(Ordering::Relaxed) {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    };
    tokio::time::timeout(Duration::from_secs(5), wait)
        .await
        .is_ok()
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
    query(&fake, id, "endless", "/", 0);
    assert!(set(&executor.started).await);
    fake.behave(|b| b.env = Some((500, String::new())));
    fake.order(Order::Close);
    daemon.online(false).await;
    daemon.stop().await;
    assert!(set(&executor.cancelled).await);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_burst_of_commands_is_kept_whole() {
    let (mut fake, mut daemon, id) = connected().await;
    for _ in 0..5000 {
        command(&fake, id, "SendNodeInstances", vec![]);
    }
    query(&fake, id, "after", "/ok", 0);
    reply(&mut fake, "after").await;
    let kept = std::iter::from_fn(|| daemon.commands.try_recv().ok()).count();
    assert_eq!(kept, 5000);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_burst_of_queries_is_answered_whole() {
    let (mut fake, _daemon, id) = connected().await;
    // all of them wait behind this one for the only worker
    query(&fake, id, "first", "/sleep/300", 0);
    for n in 0..3000 {
        query(&fake, id, &format!("burst{n}"), "/ok", 60_000);
    }
    for n in 0..3000 {
        let (head, _) = reply(&mut fake, &format!("burst{n}")).await;
        assert_eq!(head["http-code"], 200, "{n}");
    }
}

/// A part of the connection that panics is started again.
#[tokio::test(flavor = "multi_thread")]
async fn a_panic_in_the_session_is_not_the_end_of_the_connection() {
    let fake = FakeCloud::start().await;
    let mut daemon = daemon(&fake, |_| {});
    // at the first connection update
    daemon.agent.fails_once.store(true, Ordering::SeqCst);
    daemon.claim_and_run(&fake).await;
    daemon.online(true).await;
    assert!(!daemon.agent.fails_once.load(Ordering::SeqCst));
    assert!(!daemon.task.as_ref().unwrap().is_finished());
    daemon.stop().await;
}

/// Whatever the connection does when it is told to stop: it ends, and Cloud hears a goodbye for each hello.
#[tokio::test(flavor = "multi_thread")]
async fn a_stop_or_a_claim_at_any_moment_leaves_nothing_behind() {
    let rounds = (0..24u64).map(|round| async move {
        let mut fake = FakeCloud::start().await;
        let mut daemon = daemon(&fake, |_| {});
        daemon.claim_and_run(&fake).await;
        let moment = Duration::from_millis(round * 7);
        tokio::time::sleep(moment).await;
        if round % 2 == 1 {
            // the session of the first claim, or the attempt for it, gives way
            let second = daemon.cloud.claim(&Daemon::request(&fake)).await.unwrap();
            daemon.cloud.load_claiming_state().await;
            tokio::time::sleep(moment).await;
            assert_eq!(daemon.cloud.claim_id(), Some(second));
        }
        daemon.stop().await;
        let link = *daemon.cloud.link().borrow();
        assert!(!link.online && !daemon.cloud.online(), "round {round}");
        assert!(
            !daemon.cloud.has_topic(Topic::NodeInstanceInfo),
            "round {round}"
        );

        // what was sent is there once the fake Cloud saw the ends
        tokio::time::sleep(Duration::from_millis(300)).await;
        let of_connection = fake.drain().into_iter().filter_map(|seen| match seen {
            Seen::Publish { topic, payload } => Some((topic, payload)),
            _ => None,
        });
        let mut open: Option<String> = None;
        for (topic, payload) in of_connection {
            let update = decode("UpdateAgentConnection", &payload);
            match (update["reachable"] == true, &open) {
                (true, None) => open = Some(topic),
                (false, Some(hello)) if *hello == topic => open = None,
                _ => panic!("round {round}: {update} while {open:?}"),
            }
        }
        assert_eq!(open, None, "round {round}");
    });
    let rounds: Vec<_> = rounds.map(tokio::spawn).collect();
    for round in rounds {
        round.await.unwrap();
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_delay_that_comes_during_the_goodbye_counts() {
    let (mut fake, mut daemon, id) = connected().await;
    // the second is read while the goodbye for the first is on its way
    command(&fake, id, "DisconnectReq", vec![]);
    command(&fake, id, "DisconnectReq", field_number(1, 3600));
    fake.expect("the end", |s| matches!(s, Seen::Closed).then_some(()))
        .await;
    long_delay(&daemon).await;
    daemon.stop().await;
}

/// The next attempt is about an hour away.
async fn long_delay(daemon: &Daemon) {
    let waits = async {
        while daemon.json()["last-backoff-value"].as_f64() < Some(3000.0) {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    };
    let waits = tokio::time::timeout(Duration::from_secs(5), waits).await;
    assert!(waits.is_ok(), "{}", daemon.json());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_reload_does_not_end_a_delay_that_cloud_asked_for() {
    let (mut fake, mut daemon, id) = connected().await;
    command(&fake, id, "DisconnectReq", field_number(1, 3600));
    // all of the goodbye is there: the daemon is offline before the broker has read it
    fake.expect("the end", |s| matches!(s, Seen::Closed).then_some(()))
        .await;
    long_delay(&daemon).await;
    fake.drain();
    for _ in 0..3 {
        daemon.cloud.load_claiming_state().await;
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    // a delay of the usual kind would be the first, which is none
    tokio::time::sleep(Duration::from_millis(500)).await;
    long_delay(&daemon).await;
    let seen = fake.drain();
    assert!(seen.is_empty(), "{seen:?}");
    daemon.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_new_claim_does_not_wait_for_the_delay_of_the_old_one() {
    let (mut fake, mut daemon, id) = connected().await;
    // the ban has a wait of its own, so the delay is still there when a reload lifts the ban
    let ban = [field_number(1, 3600), field_number(2, 1)].concat();
    command(&fake, id, "DisconnectReq", ban);
    daemon.online(false).await;
    let second = daemon.cloud.claim(&Daemon::request(&fake)).await.unwrap();
    daemon.cloud.load_claiming_state().await;
    fake.expect("hello of the new claim", |s| match s {
        Seen::Publish { topic: t, .. } => (t == topic("agent-connection", second)).then_some(()),
        _ => None,
    })
    .await;
    daemon.stop().await;
}

/// `netdatacli write-config`, or the address that a parent tells.
#[tokio::test(flavor = "multi_thread")]
async fn a_setting_that_is_only_written_leaves_the_session_alone() {
    let (mut fake, mut daemon, id) = connected().await;
    daemon.cloud.set_conf_value("url", "https://localhost:1");
    for msg_id in ["one", "two", "three"] {
        query(&fake, id, msg_id, "/ok", 0);
        assert_eq!(reply(&mut fake, msg_id).await.0["http-code"], 200);
    }
    assert!(daemon.cloud.online());
    assert_eq!(daemon.json()["reconnect-count"], 0);
    daemon.stop().await;
}
