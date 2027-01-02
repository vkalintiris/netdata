// SPDX-License-Identifier: GPL-3.0-or-later

mod connection;
mod https;

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};

use rustls::pki_types::CertificateDer;
use serde_json::{Value, json};
use tokio::{sync::mpsc, time::Instant};
use uuid::Uuid;

use crate::tls::{Identity, TlsServer};

/// What the fake Cloud saw.
#[derive(Debug, Clone)]
pub enum Seen {
    Claim {
        id: String,
        body: Value,
    },
    /// The path of the request for `/env`.
    Env(String),
    Challenge,
    Password(Value),
    Connect {
        client_id: String,
        username: String,
        password: String,
        will_topic: String,
        will: Vec<u8>,
    },
    Subscribe(String),
    Publish {
        topic: String,
        payload: Vec<u8>,
    },
    /// MQTT DISCONNECT.
    Disconnect,
    /// The end of a connection that began with CONNECT.
    Closed,
}

/// Where the MQTT connection goes wrong.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Mqtt {
    #[default]
    Good,
    CloseAfterTls,
    GarbageUpgrade,
    CloseAfterUpgrade,
    CloseAfterConnect,
    GarbageAfterConnect,
    Silent,
    /// CONNACK announces a small maximum packet size.
    SmallPackets,
}

/// How the fake Cloud treats the requests that come from now on. By default they succeed.
#[derive(Debug, Clone, Default)]
pub struct Behavior {
    /// Status and body instead of success, for each request. With the status 0 the connection ends without an answer.
    pub claim: Option<(u16, String)>,
    pub env: Option<(u16, String)>,
    pub challenge: Option<(u16, String)>,
    pub password: Option<(u16, String)>,
    /// `/env` is never answered.
    pub silent_env: bool,
    pub mqtt: Mqtt,
}

/// What a test wants from the MQTT connection.
enum Order {
    Publish(String, Vec<u8>),
    Close,
}

/// Ends with the runtime of the test.
pub struct FakeCloud {
    pub port: u16,
    /// The CA that signed the certificate of the server.
    pub ca: CertificateDer<'static>,
    pub ca_pem: String,
    server: Server,
    seen: mpsc::UnboundedReceiver<Seen>,
    /// What [`FakeCloud::message`] passed over.
    kept: VecDeque<Seen>,
}

/// The part that the tasks of the connections share.
#[derive(Clone)]
struct Server {
    port: u16,
    behavior: Arc<Mutex<Behavior>>,
    /// To the newest MQTT connection.
    orders: Arc<Mutex<Option<mpsc::UnboundedSender<Order>>>>,
    seen: mpsc::UnboundedSender<Seen>,
    /// Public keys by claim id.
    keys: Arc<Mutex<HashMap<String, Vec<u8>>>>,
    /// What the last challenge has in it.
    secret: Arc<Mutex<Vec<u8>>>,
}

impl Server {
    fn saw(&self, seen: Seen) {
        // the test may have ended
        let _ = self.seen.send(seen);
    }
}

/// The topic that the fake Cloud gives to an agent for the messages of this name.
pub fn topic(name: &str, claim_id: Uuid) -> String {
    format!("/agent/{claim_id}/{name}")
}

/// The two parts of a reply to a query: the head in JSON, and the HTTP answer, which is empty when there is none.
pub fn parse_reply(payload: &[u8]) -> (Value, Vec<u8>) {
    const SEPARATOR: &[u8] = b"\r\n\r\n";
    let at = payload.windows(4).position(|bytes| bytes == SEPARATOR);
    let (head, rest) = payload.split_at(at.unwrap_or(payload.len()));
    let http = rest.strip_prefix(SEPARATOR).unwrap_or_default();
    (serde_json::from_slice(head).unwrap(), http.to_vec())
}

impl FakeCloud {
    pub async fn start() -> Self {
        let (identity, ca) = Identity::signed(&["127.0.0.1", "localhost"]);
        let tls = TlsServer::start(identity).await;
        let (saw, seen) = mpsc::unbounded_channel();
        let server = Server {
            port: tls.address.port(),
            behavior: Arc::default(),
            orders: Arc::default(),
            seen: saw,
            keys: Arc::default(),
            secret: Arc::default(),
        };
        tokio::spawn({
            let server = server.clone();
            async move {
                while let Ok((socket, _)) = tls.listener.accept().await {
                    let (acceptor, server) = (tls.acceptor.clone(), server.clone());
                    tokio::spawn(async move {
                        if let Ok(stream) = acceptor.accept(socket).await {
                            server.serve(stream).await;
                        }
                    });
                }
            }
        });
        Self {
            port: server.port,
            ca: ca.der().clone(),
            ca_pem: ca.pem(),
            server,
            seen,
            kept: VecDeque::new(),
        }
    }

    pub fn url(&self) -> String {
        format!("https://127.0.0.1:{}", self.port)
    }

    pub fn behave(&self, change: impl FnOnce(&mut Behavior)) {
        change(&mut self.server.behavior.lock().unwrap());
    }

    fn order(&self, order: Order) {
        let orders = self.server.orders.lock().unwrap();
        let orders = orders.as_ref().expect("a connection");
        assert!(orders.send(order).is_ok(), "the connection is there");
    }

    /// Ends the MQTT connection.
    pub fn close(&self) {
        self.order(Order::Close);
    }

    /// Sends a command. Its name is the last part of the topic.
    pub fn command(&self, claim_id: Uuid, name: &str, payload: Vec<u8>) {
        let topic = topic(&format!("inbox-cmd-v1/{name}"), claim_id);
        self.order(Order::Publish(topic, payload));
    }

    /// Sends an HTTP request. The reply goes to a topic that ends with `id`. Without a limit when `timeout_ms` is 0.
    pub fn query(&self, claim_id: Uuid, id: &str, request: &str, timeout_ms: u64) {
        let head = json!({"type": "http", "msg-id": id, "version": 2, "timeout": timeout_ms,
                          "callback-topic": format!("/replies/{id}")});
        self.command(
            claim_id,
            "cmd",
            format!("{head}\r\n\r\n{request}").into_bytes(),
        );
    }

    /// The first of what was seen that `pick` takes. What came before is dropped. `what` stands in the message when it does
    /// not come.
    pub async fn expect<T>(&mut self, what: &str, mut pick: impl FnMut(Seen) -> Option<T>) -> T {
        let end = Instant::now() + nd_test::LIMIT;
        loop {
            let seen = match self.kept.pop_front() {
                Some(seen) => seen,
                None => self.next(what, end).await,
            };
            if let Some(found) = pick(seen) {
                return found;
            }
        }
    }

    /// The payload of the next message on the topic with this name, as [`FakeCloud::expect`].
    pub async fn publication(&mut self, name: &str) -> Vec<u8> {
        let end = format!("/{name}");
        self.expect(name, |seen| match seen {
            Seen::Publish { topic, payload } if topic.ends_with(&end) => Some(payload),
            _ => None,
        })
        .await
    }

    /// The first message on the topic with this name that `pick` takes, for what comes in no fixed order: what came before is
    /// kept.
    pub async fn message<T>(&mut self, name: &str, pick: impl Fn(&[u8]) -> Option<T>) -> T {
        let topic_end = format!("/{name}");
        let end = Instant::now() + nd_test::LIMIT;
        let mut at = 0;
        loop {
            if at == self.kept.len() {
                let seen = self.next(name, end).await;
                self.kept.push_back(seen);
            }
            if let Seen::Publish { topic, payload } = &self.kept[at]
                && topic.ends_with(&topic_end)
                && let Some(found) = pick(payload)
            {
                self.kept.remove(at);
                return found;
            }
            at += 1;
        }
    }

    /// `end` is that of the whole wait for `what`: the agent may go on sending other things for ever.
    async fn next(&mut self, what: &str, end: Instant) -> Seen {
        tokio::time::timeout_at(end, self.seen.recv())
            .await
            .unwrap_or_else(|_| panic!("the fake Cloud never saw {what}"))
            .expect("the fake Cloud holds the other end")
    }

    /// All that was seen and not asked for yet.
    pub fn drain(&mut self) -> Vec<Seen> {
        let mut seen: Vec<_> = self.kept.drain(..).collect();
        seen.extend(std::iter::from_fn(|| self.seen.try_recv().ok()));
        seen
    }
}
