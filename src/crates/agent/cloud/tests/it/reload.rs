// SPDX-License-Identifier: GPL-3.0-or-later

use std::time::Duration;

use nd_cloud::*;
use nd_cloud_test::{FakeCloud, Seen, field_number, topic};
use nd_test::wait_until_async;
use serde_json::{Value, json};
use uuid::Uuid;

use super::*;

#[tokio::test(flavor = "multi_thread")]
async fn a_reload_that_changes_nothing_leaves_the_session_alone() {
    let (mut fake, daemon, id) = connected().await;
    *daemon.agent.node_id.lock().unwrap() = Some(Uuid::new_v4());
    let said = daemon.reload().await;
    assert_eq!(
        said,
        "Netdata Agent is claimed to Netdata Cloud and is currently online."
    );
    assert_same_session(&mut fake, &daemon, id).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn another_url_or_claim_begins_another_session() {
    let (mut fake, mut daemon, first) = connected().await;
    *daemon.agent.node_id.lock().unwrap() = Some(Uuid::new_v4());

    // another URL for the same claim is a change
    let conf = daemon.at("lib/cloud.d/cloud.conf");
    let text = std::fs::read_to_string(&conf).unwrap();
    std::fs::write(&conf, text.replace("127.0.0.1", "localhost")).unwrap();
    daemon.reload().await;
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
    daemon.reload().await;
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
async fn after_unclaiming_everybody_says_so() {
    let (_fake, mut daemon, _) = connected().await;
    let cloud_dir = daemon.at("lib/cloud.d");
    std::fs::remove_file(cloud_dir.join("cloud.conf")).unwrap();
    std::fs::remove_file(cloud_dir.join("claimed_id")).unwrap();
    let said = daemon.reload().await;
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
async fn an_unreadable_cloud_conf_on_reload_keeps_the_old_values() {
    let (mut fake, daemon, id) = connected().await;
    let conf = daemon.at("lib/cloud.d/cloud.conf");
    std::fs::remove_file(&conf).unwrap();
    // unreadable for root too
    std::fs::create_dir(&conf).unwrap();
    fake.drain();
    assert!(daemon.cloud.load_claiming_state().await);
    assert_eq!(daemon.cloud.url(), fake.url());
    assert_eq!(daemon.cloud.claim_id(), Some(id));
    assert_same_session(&mut fake, &daemon, id).await;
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
    fake.behave(|b| b.silent_env = true);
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
    wait_until_async("the wait for the next attempt", || {
        daemon.json()["last-backoff-value"].as_f64() == Some(600.0)
    })
    .await;
    fake.behave(|b| b.silent_env = true);
    daemon.cloud.load_claiming_state().await;
    env_request(&mut fake).await;
    assert_no_delay(&daemon);
    daemon.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_reload_that_changes_nothing_leaves_an_attempt_alone() {
    let mut fake = FakeCloud::start().await;
    let mut daemon = daemon(&fake, |c| c.timing.https = Duration::from_secs(600));
    fake.behave(|b| b.silent_env = true);
    daemon.claim_and_run(&fake).await;
    env_request(&mut fake).await;
    daemon.cloud.load_claiming_state().await;
    // another attempt would come at once, or after the second delay, which is less than two seconds
    tokio::time::sleep(Duration::from_millis(2500)).await;
    let seen = fake.drain();
    assert!(seen.is_empty(), "{seen:?}");
    daemon.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_reload_does_not_end_a_delay_that_cloud_asked_for() {
    let (mut fake, mut daemon, id) = connected().await;
    fake.command(id, "DisconnectReq", field_number(1, 3600));
    // all of the goodbye is there: the daemon is offline before the broker has read it
    fake.expect("the end", |s| matches!(s, Seen::Closed).then_some(()))
        .await;
    long_delay(&daemon).await;
    fake.drain();
    for _ in 0..3 {
        daemon.cloud.load_claiming_state().await;
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    // a delay of the usual kind would be the first, which is none: Cloud would see an attempt by now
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
    fake.command(id, "DisconnectReq", ban);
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
