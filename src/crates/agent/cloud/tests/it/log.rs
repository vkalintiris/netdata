// SPDX-License-Identifier: GPL-3.0-or-later

use std::time::Duration;

use nd_cloud_test::FakeCloud;
use nd_test::{Log, ThisTest, this_test, wait_until_async};
use uuid::Uuid;

use super::*;

/// Runs `test` in a process of its own, whose whole log goes to the [`Log`]. Among other tests lines could come from them, and
/// `tracing` can turn a line off for all when a thread without a subscriber comes to it first.
pub fn with_log(this: ThisTest, test: impl AsyncFnOnce(Log)) {
    this.alone(
        |_| {},
        || {
            let log = Log::of_this_process();
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            runtime.block_on(test(log));
        },
    );
}

fn count(log: &Log, part: &str) -> usize {
    let lines = log.lines();
    lines.iter().filter(|line| line.contains(part)).count()
}

#[test]
fn a_private_key_that_cannot_be_loaded_is_logged_once_for_each_change() {
    with_log(this_test!(), async |log| {
        let fake = FakeCloud::start().await;
        let mut daemon = daemon(&fake, |_| {});
        daemon.cloud.claim(&Daemon::request(&fake)).await.unwrap();
        let key = daemon.at("lib/cloud.d/private.pem");
        std::fs::remove_file(&key).unwrap();
        assert!(daemon.cloud.load_claiming_state().await);
        daemon.run();

        let logged = async |times| {
            let count = || count(&log, "unable to load private key");
            wait_until_async("the line", || count() >= times).await;
            // some more looks for the key, which should add nothing
            tokio::time::sleep(Duration::from_millis(200)).await;
            assert_eq!(count(), times);
        };
        logged(1).await;
        std::fs::write(&key, "not a key").unwrap();
        logged(2).await;
        daemon.stop().await;
    });
}

#[test]
fn lines_go_to_the_logs_where_users_look_for_them() {
    with_log(this_test!(), async |log| {
        let fake = FakeCloud::start().await;
        let mut daemon = daemon(&fake, |config| config.conversation_log = true);
        daemon.claim_and_run(&fake).await;
        daemon.online(true).await;
        fake.close();
        daemon.online(false).await;
        daemon.stop().await;

        let lines = log.lines();
        let has = |parts: &[&str]| {
            let mut lines = lines.iter();
            lines.any(|line| parts.iter().all(|part| line.contains(part)))
        };
        let id = "msg_id=\"acb33cb95778476baac702eb7e4e151d\"";
        assert!(has(&[id, "connection status: connected"]), "{lines:#?}");
        let of_the_id = lines.iter().filter(|line| line.contains(id));
        assert!(
            of_the_id.count() >= 2,
            "the end of the connection has it too"
        );
        assert!(has(&["source=\"access\"", "ACLK CONNECTED"]));
        assert!(has(&["source=\"access\"", "ACLK DISCONNECTED"]));
        assert!(has(&["source=\"aclk\"", "direction:OUTGOING"]));
    });
}

#[test]
fn a_claim_without_cloud_conf_is_warned_of_once() {
    with_log(this_test!(), async |log| {
        let fake = FakeCloud::start().await;
        let daemon = daemon(&fake, |_| {});
        let cloud_dir = daemon.at("lib/cloud.d");
        std::fs::write(cloud_dir.join("claimed_id"), Uuid::new_v4().to_string()).unwrap();
        for _ in 0..3 {
            assert!(daemon.cloud.load_claiming_state().await);
        }
        let file = cloud_dir.join("cloud.conf").display().to_string();
        assert_eq!(count(&log, &format!("there is no '{file}'")), 1);
    });
}
