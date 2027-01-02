// SPDX-License-Identifier: GPL-3.0-or-later

use std::time::Duration;

use nd_cloud::proto::Topic;
use nd_cloud::*;
use nd_cloud_test::{FakeCloud, Seen, field_number, field_text, topic};
use nd_test::{LIMIT, wait_until_async};
use serde_json::Value;
use uuid::Uuid;

use super::*;

#[tokio::test(flavor = "multi_thread")]
async fn the_will_and_the_hello_say_who_is_there() {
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
}

#[tokio::test(flavor = "multi_thread")]
async fn the_state_shows_the_session() {
    let (_fake, daemon, id) = connected().await;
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
}

#[tokio::test(flavor = "multi_thread")]
async fn messages_go_to_their_topics_under_the_claim() {
    let (mut fake, daemon, id) = connected().await;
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
}

#[tokio::test(flavor = "multi_thread")]
async fn commands_of_cloud_reach_the_agent() {
    let (fake, mut daemon, id) = connected().await;
    let mut start = field_text(1, "node");
    start.extend(field_number(5, 7));
    fake.command(id, "StartAlarmStreaming", start);
    fake.command(id, "StreamChartsAndDimensions", vec![]);
    fake.command(id, "SomethingNew", vec![1, 2, 3]);
    fake.command(id, "StopStreamingContexts", field_text(2, "node"));
    fake.command(id, "SendAlarmSnapshot", field_text(1, "node"));
    fake.command(id, "ContextsCheckpoint", field_text(2, "node"));
    fake.command(id, "StopStreamingContexts", field_text(2, "node"));
    fake.command(id, "SendNodeInstances", vec![0xff; 40]);
    let mut got = Vec::new();
    for _ in 0..5 {
        got.push(
            tokio::time::timeout(LIMIT, daemon.commands.recv())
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
}

#[tokio::test(flavor = "multi_thread")]
async fn the_end_says_goodbye() {
    let (mut fake, mut daemon, _) = connected().await;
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
            node_id: Uuid::new_v4(),
            collectors: &[]
        }),
        Err(SendError::Offline)
    ));
    let state = daemon.json();
    assert_eq!(state["pending-mqtt-pubacks"], 0);
    assert!(state["last-disconnect-time-utc"].is_string());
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

/// `netdatacli write-config`, or the address that a parent tells.
#[tokio::test(flavor = "multi_thread")]
async fn a_setting_that_is_only_written_leaves_the_session_alone() {
    let (mut fake, mut daemon, id) = connected().await;
    daemon.cloud.set_conf_value("url", "https://localhost:1");
    assert_same_session(&mut fake, &daemon, id).await;
    daemon.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn commands_over_the_queue_are_dropped_and_the_session_stays() {
    let mut fake = FakeCloud::start().await;
    let mut daemon = daemon(&fake, |c| c.inbound_limit = std::mem::size_of::<Inbound>());
    let id = daemon.claim_and_run(&fake).await;
    daemon.online(true).await;
    for _ in 0..50 {
        fake.command(id, "SendNodeInstances", vec![]);
    }
    fake.query(id, "after", &get("/ok"), 0);
    reply(&mut fake, "after").await;
    assert_eq!(
        daemon.commands.recv().await,
        Some(Inbound::SendNodeInstances)
    );
    assert!(daemon.commands.try_recv().is_err());
    assert!(daemon.cloud.online());
    daemon.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_burst_of_commands_is_kept_whole() {
    let (mut fake, mut daemon, id) = connected().await;
    for _ in 0..5000 {
        fake.command(id, "SendNodeInstances", vec![]);
    }
    fake.query(id, "after", &get("/ok"), 0);
    reply(&mut fake, "after").await;
    let kept = std::iter::from_fn(|| daemon.commands.try_recv().ok()).count();
    assert_eq!(kept, 5000);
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

        // all that was sent is there when the fake Cloud saw the end of each connection
        let mut seen = Vec::new();
        wait_until_async("the end of the connections", || {
            seen.extend(fake.drain());
            let count = |is: fn(&Seen) -> bool| seen.iter().filter(|seen| is(seen)).count();
            count(|seen| matches!(seen, Seen::Connect { .. }))
                == count(|seen| matches!(seen, Seen::Closed))
        })
        .await;
        let of_connection = seen.into_iter().filter_map(|seen| match seen {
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
