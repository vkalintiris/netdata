// SPDX-License-Identifier: GPL-3.0-or-later
//! A fake Netdata Cloud on the loopback interface (HTTPS, and MQTT 5 over WebSocket), and a fake
//! Agent for it to talk to.
#![allow(dead_code)]

pub mod log;

use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use aws_lc_rs::rsa::{OAEP_SHA1_MGF1SHA1, OaepPublicEncryptingKey, PublicEncryptingKey};
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use nd_cloud::*;
use rcgen::{BasicConstraints, CertificateParams, IsCa, Issuer, KeyPair};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use serde_json::{Value, json};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::mpsc;
use tokio_rustls::TlsAcceptor;
use uuid::Uuid;

pub const WAIT: Duration = Duration::from_secs(20);

/// What the fake Cloud saw.
#[derive(Debug, Clone)]
pub enum Seen {
    Claim {
        id: String,
        body: Value,
    },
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
    /// The MQTT connection ended.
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

#[derive(Debug, Clone, Default)]
pub struct Behavior {
    /// Status and body instead of success.
    pub claim: Option<(u16, String)>,
    pub env: Option<(u16, String)>,
    pub challenge: Option<(u16, String)>,
    pub password: Option<(u16, String)>,
    pub slow_env: bool,
    pub mqtt: Mqtt,
}

pub enum Order {
    Publish(String, Vec<u8>),
    Close,
}

pub struct FakeCloud {
    pub port: u16,
    pub ca_pem: String,
    pub ca: CertificateDer<'static>,
    behavior: Arc<Mutex<Behavior>>,
    orders: Arc<Mutex<Option<mpsc::UnboundedSender<Order>>>>,
    seen: mpsc::UnboundedReceiver<Seen>,
}

#[derive(Clone)]
struct Server {
    behavior: Arc<Mutex<Behavior>>,
    orders: Arc<Mutex<Option<mpsc::UnboundedSender<Order>>>>,
    seen: mpsc::UnboundedSender<Seen>,
    /// Public keys by claim id.
    keys: Arc<Mutex<HashMap<String, Vec<u8>>>>,
    secret: Arc<Mutex<Vec<u8>>>,
    port: u16,
}

pub fn topic(name: &str, claim_id: Uuid) -> String {
    format!("/agent/{claim_id}/{name}")
}

// the C Agent refuses a reply that lacks any of these but the manifest one
const TOPICS: [&str; 21] = [
    "inbox-cmd",
    "inbox-cmd-v1",
    "agent-connection",
    "create-node-instance",
    "node-instance-connection",
    "node-instance-info",
    "alarm-log-v2",
    "alarm-config",
    "alarm-snapshot-v2",
    "node-instance-collectors",
    "contexts-snapshot",
    "contexts-updated",
    "chart",
    "alarms",
    "meta",
    "node-instance-manifest",
    "chart-and-dims-updated",
    "chart-configs-updated",
    "reset-charts",
    "chart-retention-updated",
    "alarm-checkpoint",
];

impl FakeCloud {
    pub async fn start() -> Self {
        let ca_key = KeyPair::generate().unwrap();
        let mut ca_params = CertificateParams::new(Vec::new()).unwrap();
        ca_params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        let name = rcgen::DnType::CommonName;
        ca_params.distinguished_name.push(name, "fake cloud CA");
        let ca_cert = ca_params.self_signed(&ca_key).unwrap();
        let issuer = Issuer::new(ca_params, ca_key);
        let key = KeyPair::generate().unwrap();
        let cert = CertificateParams::new(vec!["127.0.0.1".into(), "localhost".into()])
            .unwrap()
            .signed_by(&key, &issuer)
            .unwrap();
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let tls = rustls::ServerConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(
                vec![cert.der().clone()],
                PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(key.serialize_der())),
            )
            .unwrap();
        let acceptor = TlsAcceptor::from(Arc::new(tls));

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let (seen_tx, seen) = mpsc::unbounded_channel();
        let server = Server {
            behavior: Arc::default(),
            orders: Arc::default(),
            seen: seen_tx,
            keys: Arc::default(),
            secret: Arc::default(),
            port,
        };
        let cloud = Self {
            port,
            ca_pem: ca_cert.pem(),
            ca: ca_cert.der().clone(),
            behavior: server.behavior.clone(),
            orders: server.orders.clone(),
            seen,
        };
        tokio::spawn(async move {
            while let Ok((socket, _)) = listener.accept().await {
                let (acceptor, server) = (acceptor.clone(), server.clone());
                tokio::spawn(async move {
                    if let Ok(stream) = acceptor.accept(socket).await {
                        server.serve(stream).await;
                    }
                });
            }
        });
        cloud
    }

    pub fn url(&self) -> String {
        format!("https://127.0.0.1:{}", self.port)
    }

    pub fn behave(&self, change: impl FnOnce(&mut Behavior)) {
        change(&mut self.behavior.lock().unwrap());
    }

    pub fn order(&self, order: Order) {
        let orders = self.orders.lock().unwrap();
        orders.as_ref().unwrap().send(order).unwrap();
    }

    /// Skips what does not match.
    pub async fn expect<T>(&mut self, what: &str, mut pick: impl FnMut(Seen) -> Option<T>) -> T {
        let found = async {
            loop {
                let seen = self.seen.recv().await.expect("the fake cloud stopped");
                if let Some(found) = pick(seen) {
                    return found;
                }
            }
        };
        tokio::time::timeout(WAIT, found)
            .await
            .unwrap_or_else(|_| panic!("the fake cloud never saw {what}"))
    }

    pub async fn publication(&mut self, name: &str) -> Vec<u8> {
        let suffix = format!("/{name}");
        self.expect(name, |seen| match seen {
            Seen::Publish { topic, payload } if topic.ends_with(&suffix) => Some(payload),
            _ => None,
        })
        .await
    }

    pub fn drain(&mut self) -> Vec<Seen> {
        std::iter::from_fn(|| self.seen.try_recv().ok()).collect()
    }
}

async fn read_head<S: AsyncRead + Unpin>(stream: &mut S) -> Option<(String, Vec<u8>)> {
    let mut data = Vec::new();
    let mut chunk = [0u8; 4096];
    loop {
        if let Some(at) = data.windows(4).position(|w| w == b"\r\n\r\n") {
            let head = String::from_utf8_lossy(&data[..at]).into_owned();
            return Some((head, data.split_off(at + 4)));
        }
        let n = stream.read(&mut chunk).await.ok().filter(|n| *n > 0)?;
        data.extend_from_slice(&chunk[..n]);
    }
}

fn header<'a>(head: &'a str, name: &str) -> Option<&'a str> {
    head.lines().find_map(|line| {
        let (n, v) = line.split_once(':')?;
        n.eq_ignore_ascii_case(name).then_some(v.trim())
    })
}

async fn respond<S: AsyncRead + AsyncWrite + Unpin>(stream: &mut S, status: u16, body: &str) {
    // status 0: the server goes away instead of answering
    if status == 0 {
        let _ = stream.shutdown().await;
        return;
    }
    let reply = format!(
        "HTTP/1.1 {status} X\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = stream.write_all(reply.as_bytes()).await;
    // the C Agent loses a reply that arrives together with the close, and these tests are also
    // run against it by hand
    let _ = tokio::time::timeout(Duration::from_millis(200), stream.read(&mut [0; 64])).await;
    let _ = stream.shutdown().await;
}

impl Server {
    fn saw(&self, seen: Seen) {
        let _ = self.seen.send(seen);
    }

    async fn serve<S: AsyncRead + AsyncWrite + Unpin>(self, mut stream: S) {
        let Some((head, mut body)) = read_head(&mut stream).await else {
            return;
        };
        let length: usize = header(&head, "content-length")
            .and_then(|v| v.parse().ok())
            .unwrap_or(0);
        while body.len() < length {
            let mut chunk = [0u8; 4096];
            match stream.read(&mut chunk).await {
                Ok(n) if n > 0 => body.extend_from_slice(&chunk[..n]),
                _ => return,
            }
        }
        let line = head.lines().next().unwrap_or_default().to_string();
        let mut words = line.split(' ');
        let (method, path) = (words.next().unwrap(), words.next().unwrap());
        let behavior = self.behavior.lock().unwrap().clone();

        if method == "PUT" && path.starts_with("/api/v1/spaces/nodes/") {
            let id = path.rsplit('/').next().unwrap().to_string();
            let body: Value = serde_json::from_slice(&body).unwrap();
            self.saw(Seen::Claim {
                id: id.clone(),
                body: body.clone(),
            });
            if let Some((status, reply)) = behavior.claim {
                return respond(&mut stream, status, &reply).await;
            }
            let pem = body["publicKey"].as_str().unwrap();
            let der: String = pem.lines().filter(|l| !l.starts_with('-')).collect();
            self.keys
                .lock()
                .unwrap()
                .insert(id, STANDARD.decode(der).unwrap());
            respond(&mut stream, 204, "").await;
        } else if path.starts_with("/api/v1/env?") {
            self.saw(Seen::Env(path.to_string()));
            if behavior.slow_env {
                tokio::time::sleep(Duration::from_secs(600)).await;
            }
            if let Some((status, reply)) = behavior.env {
                return respond(&mut stream, status, &reply).await;
            }
            respond(&mut stream, 200, &self.env().to_string()).await;
        } else if let Some(rest) = path.strip_prefix("/auth/node/") {
            let (id, step) = rest.split_once('/').unwrap();
            if step == "challenge" {
                self.saw(Seen::Challenge);
                if let Some((status, reply)) = behavior.challenge {
                    return respond(&mut stream, status, &reply).await;
                }
                let secret = Uuid::new_v4().to_string().into_bytes();
                let der = self.keys.lock().unwrap().get(id).cloned().unwrap();
                *self.secret.lock().unwrap() = secret.clone();
                let challenge = json!({"challenge": encrypt(&der, &secret)});
                respond(&mut stream, 200, &challenge.to_string()).await;
            } else {
                let body: Value = serde_json::from_slice(&body).unwrap();
                let answer = STANDARD.decode(body["response"].as_str().unwrap()).unwrap();
                assert_eq!(answer, *self.secret.lock().unwrap());
                self.saw(Seen::Password(body));
                if let Some((status, reply)) = behavior.password {
                    return respond(&mut stream, status, &reply).await;
                }
                let claim_id = Uuid::parse_str(id).unwrap();
                respond(&mut stream, 201, &password(claim_id).to_string()).await;
            }
        } else if path == "/mqtt" {
            self.mqtt(stream, &head, body, behavior.mqtt).await;
        } else {
            respond(&mut stream, 404, "").await;
        }
    }

    fn env(&self) -> Value {
        json!({
            "authEndpoint": format!("https://127.0.0.1:{}/auth", self.port),
            "encoding": "proto",
            "transports": [
                {"type": "MQTTv9", "endpoint": "wss://127.0.0.1:1/x"},
                {"type": "MQTTv5", "endpoint": format!("wss://127.0.0.1:{}/mqtt", self.port)},
            ],
            "backoff": {"base": 2, "maxSeconds": 500, "minSeconds": 0},
            "capabilities": ["Proto", "ctx"],
        })
    }

    async fn mqtt<S: AsyncRead + AsyncWrite + Unpin>(
        self,
        mut stream: S,
        head: &str,
        mut data: Vec<u8>,
        mode: Mqtt,
    ) {
        if mode == Mqtt::CloseAfterTls {
            let _ = stream.shutdown().await;
            return;
        }
        if mode == Mqtt::GarbageUpgrade {
            let _ = stream.write_all(b"SSH-2.0-nonsense\r\n\r\n").await;
            return;
        }
        let key = header(head, "sec-websocket-key").unwrap();
        let mut hash = <sha1::Sha1 as sha1::Digest>::new();
        sha1::Digest::update(&mut hash, key);
        sha1::Digest::update(&mut hash, "258EAFA5-E914-47DA-95CA-C5AB0DC85B11");
        let accept = STANDARD.encode(sha1::Digest::finalize(hash));
        let reply = format!(
            "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n\
             Sec-WebSocket-Accept: {accept}\r\nSec-WebSocket-Protocol: mqtt\r\n\r\n"
        );
        if stream.write_all(reply.as_bytes()).await.is_err() || mode == Mqtt::CloseAfterUpgrade {
            let _ = stream.shutdown().await;
            return;
        }

        let (orders_tx, mut orders) = mpsc::unbounded_channel();
        *self.orders.lock().unwrap() = Some(orders_tx);
        let mut bytes = Vec::new();
        let mut aliases: HashMap<u16, String> = HashMap::new();
        let mut packet_id = 0u16;
        let mut chunk = vec![0u8; 16 * 1024];
        loop {
            // websocket frames to the MQTT byte stream
            while let Some((opcode, payload, used)) = frame(&data) {
                data.drain(..used);
                if opcode == 2 {
                    bytes.extend(payload);
                }
            }
            while let Some((kind, flags, body, used)) = packet(&bytes) {
                bytes.drain(..used);
                let mut out = Vec::new();
                match kind {
                    1 => {
                        self.saw(connect(&body));
                        match mode {
                            Mqtt::CloseAfterConnect => {
                                let _ = stream.shutdown().await;
                                return;
                            }
                            Mqtt::GarbageAfterConnect => out = vec![0; 16],
                            Mqtt::Silent => {}
                            Mqtt::SmallPackets => {
                                // CONNACK with Maximum Packet Size 700
                                out = vec![0x20, 8, 0, 0, 5, 0x27, 0, 0, 2, 188];
                            }
                            _ => out = vec![0x20, 3, 0, 0, 0],
                        }
                    }
                    3 => {
                        let mut r = Reader(&body);
                        let mut name = r.text();
                        let id = (flags & 0x06 != 0).then(|| r.u16());
                        let props = r.properties();
                        if let [0x23, a, b] = props[..] {
                            let alias = u16::from_be_bytes([a, b]);
                            if name.is_empty() {
                                name = aliases[&alias].clone();
                            } else {
                                aliases.insert(alias, name.clone());
                            }
                        }
                        self.saw(Seen::Publish {
                            topic: name,
                            payload: r.0.to_vec(),
                        });
                        if let Some(id) = id {
                            out = vec![0x40, 2, (id >> 8) as u8, id as u8];
                        }
                    }
                    8 => {
                        let mut r = Reader(&body);
                        let id = r.u16();
                        r.properties();
                        self.saw(Seen::Subscribe(r.text()));
                        out = vec![0x90, 4, (id >> 8) as u8, id as u8, 0, 1];
                    }
                    12 => out = vec![0xd0, 0],
                    14 => self.saw(Seen::Disconnect),
                    _ => {}
                }
                if !out.is_empty() && send(&mut stream, &out).await.is_err() {
                    self.saw(Seen::Closed);
                    return;
                }
            }
            tokio::select! {
                read = stream.read(&mut chunk) => match read {
                    Ok(n) if n > 0 => data.extend_from_slice(&chunk[..n]),
                    _ => break,
                },
                order = orders.recv() => match order {
                    Some(Order::Publish(topic, payload)) => {
                        packet_id += 1;
                        let mut body = (topic.len() as u16).to_be_bytes().to_vec();
                        body.extend(topic.as_bytes());
                        body.extend(packet_id.to_be_bytes());
                        body.push(0);
                        body.extend(payload);
                        let mut out = vec![0x32];
                        varint(&mut out, body.len());
                        out.extend(body);
                        if send(&mut stream, &out).await.is_err() {
                            break;
                        }
                    }
                    Some(Order::Close) | None => break,
                },
            }
        }
        // a TLS close, so that the client sees an end and not a broken socket
        let _ = stream.shutdown().await;
        self.saw(Seen::Closed);
    }
}

pub fn encrypt(public_der: &[u8], plain: &[u8]) -> String {
    let key = PublicEncryptingKey::from_der(public_der).unwrap();
    let key = OaepPublicEncryptingKey::new(key).unwrap();
    let mut out = vec![0; key.ciphertext_size()];
    let n = key
        .encrypt(&OAEP_SHA1_MGF1SHA1, plain, &mut out, None)
        .unwrap()
        .len();
    out.truncate(n);
    STANDARD.encode(out)
}

fn password(claim_id: Uuid) -> Value {
    let topics: Vec<Value> = TOPICS
        .iter()
        .map(|name| json!({"name": name, "topic": format!("/agent/#{{claim_id}}/{name}")}))
        .chain([json!({"name": "something-new", "topic": "/x"})])
        .collect();
    json!({"clientID": claim_id.to_string(), "username": "user", "password": "pass", "topics": topics})
}

async fn send<S: AsyncWrite + Unpin>(stream: &mut S, payload: &[u8]) -> std::io::Result<()> {
    let mut out = vec![0x82];
    match payload.len() {
        n if n < 126 => out.push(n as u8),
        n if n <= 0xffff => {
            out.push(126);
            out.extend((n as u16).to_be_bytes());
        }
        n => {
            out.push(127);
            out.extend((n as u64).to_be_bytes());
        }
    }
    out.extend(payload);
    stream.write_all(&out).await?;
    stream.flush().await
}

/// A masked client frame: opcode, payload, bytes used.
fn frame(data: &[u8]) -> Option<(u8, Vec<u8>, usize)> {
    let opcode = data.first()? & 0x0f;
    let (length, at) = match data.get(1)? & 0x7f {
        126 => (
            u16::from_be_bytes(data.get(2..4)?.try_into().ok()?) as usize,
            4,
        ),
        127 => (
            u64::from_be_bytes(data.get(2..10)?.try_into().ok()?) as usize,
            10,
        ),
        n => (n as usize, 2),
    };
    let mask = data.get(at..at + 4)?;
    let body = data.get(at + 4..at + 4 + length)?;
    let body = body
        .iter()
        .enumerate()
        .map(|(i, b)| b ^ mask[i % 4])
        .collect();
    Some((opcode, body, at + 4 + length))
}

/// Type, flags, variable header and payload, bytes used.
fn packet(data: &[u8]) -> Option<(u8, u8, Vec<u8>, usize)> {
    let first = *data.first()?;
    let (mut length, mut shift, mut at) = (0usize, 0, 1);
    loop {
        let byte = *data.get(at)?;
        at += 1;
        length |= usize::from(byte & 0x7f) << shift;
        shift += 7;
        if byte & 0x80 == 0 {
            break;
        }
    }
    let body = data.get(at..at + length)?.to_vec();
    Some((first >> 4, first & 0x0f, body, at + length))
}

fn varint(out: &mut Vec<u8>, mut n: usize) {
    loop {
        let byte = (n % 128) as u8;
        n /= 128;
        out.push(if n > 0 { byte | 0x80 } else { byte });
        if n == 0 {
            break;
        }
    }
}

struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> &'a [u8] {
        let (a, b) = self.0.split_at(n);
        self.0 = b;
        a
    }
    fn u16(&mut self) -> u16 {
        u16::from_be_bytes(self.take(2).try_into().unwrap())
    }
    fn binary(&mut self) -> Vec<u8> {
        let n = self.u16() as usize;
        self.take(n).to_vec()
    }
    fn text(&mut self) -> String {
        String::from_utf8(self.binary()).unwrap()
    }
    /// Short property blocks only.
    fn properties(&mut self) -> Vec<u8> {
        let n = self.take(1)[0] as usize;
        self.take(n).to_vec()
    }
}

fn connect(body: &[u8]) -> Seen {
    let mut r = Reader(body);
    assert_eq!(r.text(), "MQTT");
    let header = r.take(2);
    assert_eq!(header[0], 5);
    r.u16();
    r.properties();
    let client_id = r.text();
    r.properties();
    let will_topic = r.text();
    let will = r.binary();
    let username = r.text();
    let password = r.text();
    Seen::Connect {
        client_id,
        username,
        password,
        will_topic,
        will,
    }
}

// ---------------------------------------------------------------------------------------------

#[derive(Default)]
pub struct FakeAgent {
    pub claim_ids: Mutex<Vec<Option<Uuid>>>,
    pub acked: AtomicUsize,
    pub node_id: Mutex<Option<Uuid>>,
    pub parent: Mutex<Parent>,
    /// The next question for the capabilities panics.
    pub fails_once: std::sync::atomic::AtomicBool,
    /// Called at each question for the capabilities, before it panics: the connection asks when it says hello and
    /// when it says goodbye.
    pub asked: Mutex<Option<Box<dyn Fn() + Send>>>,
}

impl Agent for FakeAgent {
    fn capabilities(&self) -> AgentCapabilities {
        if let Some(asked) = &*self.asked.lock().unwrap() {
            asked();
        }
        assert!(
            !self.fails_once.swap(false, Ordering::SeqCst),
            "a fault on purpose"
        );
        AgentCapabilities {
            ml_capable: true,
            ml_enabled: true,
            metric_correlations_version: 1,
            health_enabled: true,
        }
    }
    fn local_node_id(&self) -> Option<Uuid> {
        *self.node_id.lock().unwrap()
    }
    fn parent(&self) -> Parent {
        *self.parent.lock().unwrap()
    }
    fn nodes(&self) -> Vec<NodeReport> {
        vec![
            NodeReport {
                hostname: "me".into(),
                machine_guid: "guid-me".into(),
                local: true,
                node_id: self.local_node_id(),
                ..NodeReport::default()
            },
            NodeReport {
                hostname: "child".into(),
                machine_guid: "guid-child".into(),
                hops: 1,
                alerts: Some(AlertSync {
                    updates: true,
                    checkpoints: 2,
                    alerts: 3,
                    snapshots: 4,
                    version: 5,
                }),
                ..NodeReport::default()
            },
        ]
    }
    fn claim_id_changed(&self, claim_id: Option<Uuid>) {
        self.claim_ids.lock().unwrap().push(claim_id);
    }
    fn message_acked(&self, _latency: Duration) {
        self.acked.fetch_add(1, Ordering::Relaxed);
    }
}

/// An HTTP proxy that tunnels `CONNECT`, and remembers the request heads.
pub async fn proxy() -> (u16, Arc<Mutex<Vec<String>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let heads: Arc<Mutex<Vec<String>>> = Arc::default();
    let seen = heads.clone();
    tokio::spawn(async move {
        while let Ok((mut client, _)) = listener.accept().await {
            let seen = seen.clone();
            tokio::spawn(async move {
                let Some((head, rest)) = read_head(&mut client).await else {
                    return;
                };
                let target = head.split(' ').nth(1).unwrap().to_string();
                seen.lock().unwrap().push(head);
                let mut server = tokio::net::TcpStream::connect(target).await.unwrap();
                server.write_all(&rest).await.unwrap();
                let ok = b"HTTP/1.1 200 Connection established\r\n\r\n";
                client.write_all(ok).await.unwrap();
                let _ = tokio::io::copy_bidirectional(&mut client, &mut server).await;
            });
        }
    });
    (port, heads)
}

/// `GET /ok`, `/sleep/<ms>` (ends early when cancelled), `/big`, `/panic`.
pub struct Executor;

impl QueryExecutor for Executor {
    fn execute(&self, request: &[u8], control: &QueryControl) -> HttpReply {
        let line = String::from_utf8_lossy(request);
        let path = line.split(' ').nth(1).unwrap_or_default();
        let mut code = 200;
        let mut body = path.as_bytes().to_vec();
        if let Some(ms) = path.strip_prefix("/sleep/") {
            let end = std::time::Instant::now() + Duration::from_millis(ms.parse().unwrap());
            while std::time::Instant::now() < end {
                if control.cancelled() {
                    code = 499;
                    break;
                }
                std::thread::sleep(Duration::from_millis(5));
            }
        }
        assert!(path != "/panic", "the executor fails on purpose");
        if path == "/big" {
            body = vec![b'x'; 4000];
        }
        HttpReply {
            code,
            data: [b"HTTP/1.1 200 OK\r\n\r\n".to_vec(), body].concat(),
        }
    }
}

pub struct Daemon {
    pub cloud: Cloud,
    pub commands: Commands,
    pub agent: Arc<FakeAgent>,
    pub dir: tempfile::TempDir,
    pub task: Option<tokio::task::JoinHandle<()>>,
}

pub fn config(dir: &std::path::Path, fake: &FakeCloud) -> Config {
    let mut config = Config::new(
        dir.join("lib"),
        dir.join("etc"),
        "11111111-2222-3333-4444-555555555555".into(),
        "testhost".into(),
        "v2.1.0".into(),
    );
    config.proxy = Some("none".into());
    config.tls_roots = Roots::Custom(vec![fake.ca.clone()]);
    config.env = Arc::new(|_| None);
    config.query_workers = 1;
    config.timing = Timing {
        banned_retry: Duration::from_millis(100),
        bad_url: Duration::from_millis(100),
        claim_poll: Duration::from_millis(20),
        claim_retry: Duration::from_millis(3),
        https: Duration::from_secs(5),
        reload_wait: Duration::from_secs(10),
        restart: Duration::from_millis(50),
    };
    config
}

pub fn prepare(dir: &std::path::Path, fake: &FakeCloud) {
    std::fs::create_dir_all(dir.join("lib/cloud.d")).unwrap();
    std::fs::create_dir_all(dir.join("etc")).unwrap();
    std::fs::write(dir.join("lib/cloud.d/trusted.pem"), &fake.ca_pem).unwrap();
}

pub fn daemon(fake: &FakeCloud, change: impl FnOnce(&mut Config)) -> Daemon {
    let dir = tempfile::tempdir().unwrap();
    prepare(dir.path(), fake);
    let mut config = config(dir.path(), fake);
    change(&mut config);
    start(config, dir)
}

pub fn start(config: Config, dir: tempfile::TempDir) -> Daemon {
    let agent = Arc::new(FakeAgent::default());
    let (cloud, commands) = Cloud::new(config, agent.clone(), Arc::new(Executor));
    Daemon {
        cloud,
        commands,
        agent,
        dir,
        task: None,
    }
}

impl Daemon {
    pub fn request(fake: &FakeCloud) -> ClaimRequest {
        ClaimRequest {
            url: fake.url(),
            token: "tok".into(),
            rooms: " a, b,,c ".into(),
            proxy: "none".into(),
            insecure: false,
        }
    }

    pub fn run(&mut self) {
        let cloud = self.cloud.clone();
        self.task = Some(tokio::spawn(async move { cloud.run().await }));
    }

    pub async fn claim_and_run(&mut self, fake: &FakeCloud) -> Uuid {
        let id = self.cloud.claim(&Self::request(fake)).await.unwrap();
        assert!(self.cloud.load_claiming_state().await);
        self.run();
        id
    }

    pub async fn online(&self, online: bool) {
        let mut link = self.cloud.link();
        tokio::time::timeout(WAIT, link.wait_for(|l| l.online == online))
            .await
            .unwrap_or_else(|_| panic!("never online={online}: {}", self.cloud.offline_reason()))
            .unwrap();
    }

    pub async fn reason(&self, wanted: &str) {
        let found = async {
            while self.cloud.offline_reason() != wanted {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        };
        tokio::time::timeout(WAIT, found)
            .await
            .unwrap_or_else(|_| panic!("reason is {}, not {wanted}", self.cloud.offline_reason()));
    }

    pub fn json(&self) -> Value {
        serde_json::from_str(&self.cloud.state_json()).unwrap()
    }

    pub async fn stop(&mut self) {
        self.cloud.stop();
        tokio::time::timeout(WAIT, self.task.take().unwrap())
            .await
            .unwrap()
            .unwrap();
    }
}

// protobuf, by hand: Cloud's messages have no encoder in the Agent
pub fn field_text(number: u8, text: &str) -> Vec<u8> {
    let mut out = vec![number << 3 | 2, text.len() as u8];
    out.extend(text.as_bytes());
    out
}

pub fn field_number(number: u8, mut value: u64) -> Vec<u8> {
    let mut out = vec![number << 3];
    while value >= 0x80 {
        out.push(value as u8 | 0x80);
        value >>= 7;
    }
    out.push(value as u8);
    out
}
