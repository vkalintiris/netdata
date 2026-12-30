// SPDX-License-Identifier: GPL-3.0-or-later
//! A message goes out in the session it was made for, or not at all. Alone in its file, because it stops a thread in a line of the log.

mod common;

use std::sync::Mutex;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::thread::JoinHandle;

use common::*;
use nd_cloud::*;
use tracing::span::{Attributes, Id, Record};
use tracing::{Event, Metadata, Subscriber};
use uuid::Uuid;

/// Stops its thread at the first line of the log, until it is told to go on.
struct Stop {
    stopped: Sender<()>,
    go_on: Mutex<Receiver<()>>,
}

impl Subscriber for Stop {
    fn enabled(&self, _: &Metadata<'_>) -> bool {
        true
    }
    fn new_span(&self, _: &Attributes<'_>) -> Id {
        Id::from_u64(1)
    }
    fn record(&self, _: &Id, _: &Record<'_>) {}
    fn record_follows_from(&self, _: &Id, _: &Id) {}
    fn event(&self, _: &Event<'_>) {
        self.stopped.send(()).unwrap();
        let _ = self.go_on.lock().unwrap().recv_timeout(WAIT);
    }
    fn enter(&self, _: &Id) {}
    fn exit(&self, _: &Id) {}
}

/// Sends a message, and stops its thread between the first look at the session and the queue. Returns what lets it go on,
/// and the thread.
fn stopped_message(cloud: &Cloud) -> (Sender<()>, JoinHandle<Result<(), SendError>>) {
    let (stopped, is_stopped) = channel();
    let (go_on, wait) = channel();
    let cloud = cloud.clone();
    let sender = std::thread::spawn(move || {
        let stop = Stop {
            stopped,
            go_on: Mutex::new(wait),
        };
        tracing::subscriber::with_default(stop, || {
            cloud.send(Outbound::NodeCollectors {
                node_id: Uuid::from_u128(1),
                collectors: &[],
            })
        })
    });
    is_stopped.recv_timeout(WAIT).unwrap();
    (go_on, sender)
}

#[tokio::test(flavor = "multi_thread")]
async fn a_message_of_the_last_session_does_not_go_out_in_the_next() {
    let mut fake = FakeCloud::start().await;
    // the line of the log is that of the conversation
    let mut daemon = daemon(&fake, |c| c.conversation_log = true);
    daemon.claim_and_run(&fake).await;
    daemon.online(true).await;
    fake.publication("agent-connection").await;

    // one goes on when the next session is about to say hello, and the hello waits for it
    let (go_on, sender) = stopped_message(&daemon.cloud);
    let (tell, sent) = channel();
    let sender = Mutex::new(Some(sender));
    *daemon.agent.asked.lock().unwrap() = Some(Box::new(move || {
        if let Some(sender) = sender.lock().unwrap().take() {
            go_on.send(()).unwrap();
            tell.send(sender.join().unwrap()).unwrap();
        }
    }));
    fake.order(Order::Close);
    let mut link = daemon.cloud.link();
    let second = link.wait_for(|link| link.online && link.connection == 2);
    tokio::time::timeout(WAIT, second).await.unwrap().unwrap();
    assert_eq!(sent.try_recv(), Ok(Err(SendError::Offline)));

    // another goes on when the next session is online
    let (go_on, sender) = stopped_message(&daemon.cloud);
    fake.order(Order::Close);
    let third = link.wait_for(|link| link.online && link.connection == 3);
    tokio::time::timeout(WAIT, third).await.unwrap().unwrap();
    go_on.send(()).unwrap();
    assert_eq!(sender.join().unwrap(), Err(SendError::Offline));

    daemon.stop().await;
    for seen in fake.drain() {
        if let Seen::Publish { topic, .. } = seen {
            assert!(topic.ends_with("/agent-connection"), "{topic}");
        }
    }
}
