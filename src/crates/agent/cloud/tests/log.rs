// SPDX-License-Identifier: GPL-3.0-or-later
//! What is logged, and how often. On its own: the subscriber is of this thread.

mod common;

use std::time::Duration;

use common::log::Log;
use common::*;

#[tokio::test]
async fn a_private_key_that_cannot_be_loaded_is_logged_once_for_each_change() {
    let log = Log::default();
    let _guard = tracing::subscriber::set_default(log.clone());
    let fake = FakeCloud::start().await;
    let mut daemon = daemon(&fake, |_| {});
    daemon.cloud.claim(&Daemon::request(&fake)).await.unwrap();
    let key = daemon.dir.path().join("lib/cloud.d/private.pem");
    std::fs::remove_file(&key).unwrap();
    assert!(daemon.cloud.load_claiming_state().await);
    daemon.run();

    // dozens of looks for the key
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(log.count("unable to load private key"), 1);
    std::fs::write(&key, "not a key").unwrap();
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(log.count("unable to load private key"), 2);
    daemon.stop().await;
}

#[tokio::test]
async fn lines_go_to_the_logs_where_users_look_for_them() {
    let log = Log::default();
    let _guard = tracing::subscriber::set_default(log.clone());
    let fake = FakeCloud::start().await;
    let mut daemon = daemon(&fake, |config| config.conversation_log = true);
    daemon.claim_and_run(&fake).await;
    daemon.online(true).await;
    fake.order(Order::Close);
    daemon.online(false).await;
    daemon.stop().await;

    let lines = log.lines();
    let has = |parts: &[&str]| {
        let mut lines = lines.iter();
        lines.any(|line| parts.iter().all(|part| line.contains(part)))
    };
    let id = "[msg_id=\"acb33cb95778476baac702eb7e4e151d\"]";
    assert!(has(&[id, "connection status: connected"]), "{lines:#?}");
    let of_the_id = lines.iter().filter(|line| line.contains(id));
    assert!(
        of_the_id.count() >= 2,
        "the end of the connection has it too"
    );
    assert!(has(&["[source=\"access\"]", "ACLK CONNECTED"]));
    assert!(has(&["[source=\"access\"]", "ACLK DISCONNECTED"]));
    assert!(has(&["[source=\"aclk\"]", "direction:OUTGOING"]));
}

#[tokio::test]
async fn a_claim_without_cloud_conf_is_warned_of_once() {
    let log = Log::default();
    let _guard = tracing::subscriber::set_default(log.clone());
    let fake = FakeCloud::start().await;
    let daemon = daemon(&fake, |_| {});
    let cloud_dir = daemon.dir.path().join("lib").join("cloud.d");
    std::fs::write(
        cloud_dir.join("claimed_id"),
        uuid::Uuid::new_v4().to_string(),
    )
    .unwrap();
    for _ in 0..3 {
        assert!(daemon.cloud.load_claiming_state().await);
    }
    let file = cloud_dir.join("cloud.conf").display().to_string();
    assert_eq!(log.count(&format!("there is no '{file}'")), 1);
}
