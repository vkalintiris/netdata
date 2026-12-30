// SPDX-License-Identifier: GPL-3.0-or-later
//! Walks the connection through its states, and shows what others see and what the log says at each step. Alone in its
//! file: the log is that of one thread, and `tracing` can turn a line off when another thread comes to it first.

mod common;

use std::sync::atomic::Ordering;
use std::time::Duration;

use common::log::Log;
use common::*;
use nd_cloud::proto::Topic;
use nd_cloud::*;
use uuid::Uuid;

/// What the handle tells of the connection now.
fn shown(cloud: &Cloud) -> String {
    let link = *cloud.link().borrow();
    let yes = |is, name: &'static str| if is { name } else { "-" };
    format!(
        "{} {} link:{}#{} {} \"{}\"",
        cloud.status().as_str(),
        yes(cloud.online(), "sends"),
        yes(link.online, "up"),
        link.connection,
        yes(cloud.has_topic(Topic::NodeInstanceInfo), "topics"),
        cloud.offline_reason(),
    )
}

/// The steps of one life: the lines of the log about the connection, and what is seen in between.
struct Walk {
    log: Log,
    daemon: Daemon,
    read: usize,
}

impl Walk {
    fn new(fake: &FakeCloud, log: Log) -> Self {
        let daemon = daemon(fake, |_| {});
        let (cloud, seen) = (daemon.cloud.clone(), log.clone());
        *daemon.agent.asked.lock().unwrap() = Some(Box::new(move || {
            seen.add(format!("SEEN {}", shown(&cloud)))
        }));
        Self {
            log,
            daemon,
            read: 0,
        }
    }

    /// Waits for the line, and returns what there was up to it.
    async fn until(&mut self, last: &str) -> Vec<String> {
        const STATUS: &str = "Netdata Cloud, ACLK connection status: ";
        let mut steps = Vec::new();
        let found = async {
            loop {
                let lines = self.log.lines();
                while let Some(line) = lines.get(self.read) {
                    self.read += 1;
                    let step = if let Some((_, status)) = line.split_once(STATUS) {
                        let status = status.split("[msg_id=").next().unwrap_or_default();
                        format!("status: {status}")
                    } else if line.contains("ACLK CONNECTED") {
                        "CONNECTED".into()
                    } else if line.contains("ACLK DISCONNECTED") {
                        "DISCONNECTED".into()
                    } else if line.contains("panicked, it is started again") {
                        "panicked".into()
                    } else if let Some(seen) = line.strip_prefix("SEEN ") {
                        seen.into()
                    } else {
                        continue;
                    };
                    let is_last = step == last;
                    steps.push(step);
                    if is_last {
                        return;
                    }
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        };
        if tokio::time::timeout(WAIT, found).await.is_err() {
            panic!("no {last:?} after {steps:#?}");
        }
        steps
    }

    /// Up to the next session, and what is seen in it.
    async fn connected(&mut self, connection: u64) -> Vec<String> {
        let mut steps = self.until("CONNECTED").await;
        let mut link = self.daemon.cloud.link();
        let up = link.wait_for(|link| link.online && link.connection == connection);
        tokio::time::timeout(WAIT, up).await.unwrap().unwrap();
        steps.push(shown(&self.daemon.cloud));
        steps
    }
}

fn disconnect(fake: &FakeCloud, id: Uuid, is_ban: bool) {
    let topic = topic("inbox-cmd-v1", id).replace("inbox-cmd-v1", "cmd-v1/DisconnectReq");
    let payload = if is_ban { field_number(2, 1) } else { vec![] };
    fake.order(Order::Publish(topic, payload));
}

// One thread, as the log is of this thread. No step depends on the time: what is waited for is a line of the log.
#[tokio::test]
async fn the_connection_walks_through_all_its_states() {
    let log = Log::default();
    let _guard = tracing::subscriber::set_default(log.clone());
    let fake = FakeCloud::start().await;
    let mut walk = Walk::new(&fake, log);
    assert_eq!(
        shown(&walk.daemon.cloud),
        "available - link:-#0 - \"offline\""
    );

    // a session begins: the hello goes out before anybody else can send
    let id = walk.daemon.claim_and_run(&fake).await;
    assert_eq!(
        walk.connected(1).await,
        [
            "offline - link:-#0 topics \"offline\"",
            "status: connected",
            "CONNECTED",
            "online sends link:up#1 topics \"connected\"",
        ]
    );

    // the server goes: no goodbye
    fake.order(Order::Close);
    let lost = "disconnected, closed by remote end";
    assert_eq!(
        walk.connected(2).await,
        [
            "DISCONNECTED",
            &format!("status: {lost}"),
            &format!("offline - link:-#1 topics \"{lost}\""),
            "status: connected",
            "CONNECTED",
            "online sends link:up#2 topics \"connected\"",
        ]
    );

    // another address: during the goodbye the link is still up, but only the connection itself sends
    let conf = walk.daemon.dir.path().join("lib/cloud.d/cloud.conf");
    let text = std::fs::read_to_string(&conf).unwrap();
    std::fs::write(&conf, text.replace("127.0.0.1", "localhost")).unwrap();
    walk.daemon.cloud.load_claiming_state().await;
    let reload = "disconnected, to reload config";
    assert_eq!(
        walk.connected(3).await,
        [
            &format!("status: {reload}"),
            &format!("offline - link:up#2 topics \"{reload}\""),
            "DISCONNECTED",
            &format!("offline - link:-#2 topics \"{reload}\""),
            "status: connected",
            "CONNECTED",
            "online sends link:up#3 topics \"connected\"",
        ]
    );

    // a panic in the goodbye, which Cloud asked for
    walk.daemon.agent.fails_once.store(true, Ordering::SeqCst);
    disconnect(&fake, id, false);
    let asked = "disconnected, due to remote request";
    assert_eq!(
        walk.connected(4).await,
        [
            &format!("status: {asked}"),
            &format!("offline - link:up#3 topics \"{asked}\""),
            "DISCONNECTED",
            "status: offline",
            "panicked",
            "offline - link:-#3 topics \"offline\"",
            "status: connected",
            "CONNECTED",
            "online sends link:up#4 topics \"connected\"",
        ]
    );

    // a panic in the hello: nobody else saw this session
    fake.order(Order::Close);
    walk.daemon.agent.fails_once.store(true, Ordering::SeqCst);
    assert_eq!(
        walk.connected(6).await,
        [
            "DISCONNECTED",
            &format!("status: {lost}"),
            &format!("offline - link:-#4 topics \"{lost}\""),
            "DISCONNECTED",
            "status: offline",
            "panicked",
            "offline - link:-#4 topics \"offline\"",
            "status: connected",
            "CONNECTED",
            "online sends link:up#6 topics \"connected\"",
        ]
    );

    // a ban does not depend on the session: it stays in the next one, until a reload
    disconnect(&fake, id, true);
    assert_eq!(
        walk.connected(7).await,
        [
            &format!("status: {asked}"),
            "banned - link:up#6 topics \"banned\"",
            "DISCONNECTED",
            "banned - link:-#6 topics \"banned\"",
            "status: connected",
            "CONNECTED",
            "banned sends link:up#7 topics \"banned\"",
        ]
    );
    walk.daemon.cloud.load_claiming_state().await;
    let up = "online sends link:up#7 topics \"connected\"";
    assert_eq!(shown(&walk.daemon.cloud), up);

    // the end keeps the reason
    walk.daemon.stop().await;
    assert_eq!(
        walk.until("DISCONNECTED").await,
        ["offline - link:up#7 topics \"connected\"", "DISCONNECTED"]
    );
    assert_eq!(
        shown(&walk.daemon.cloud),
        "offline - link:-#7 - \"connected\""
    );
}
