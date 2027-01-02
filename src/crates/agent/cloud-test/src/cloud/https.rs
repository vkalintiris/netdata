// SPDX-License-Identifier: GPL-3.0-or-later
//! The requests before the MQTT connection: the claim, `/env`, the challenge and the password.

use aws_lc_rs::rsa::{OAEP_SHA1_MGF1SHA1, OaepPublicEncryptingKey, PublicEncryptingKey};
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio_rustls::server::TlsStream;
use uuid::Uuid;

use super::{Seen, Server};
use crate::http::{header, read_head};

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

impl Server {
    pub(super) async fn serve(self, mut stream: TlsStream<TcpStream>) {
        let Ok(head) = read_head(&mut stream).await else {
            return;
        };
        let length = header(&head, "content-length").map_or(0, |length| length.parse().unwrap());
        let mut body = vec![0; length];
        if stream.read_exact(&mut body).await.is_err() {
            return;
        }
        let mut words = head.split(' ');
        let (method, path) = (words.next().unwrap(), words.next().unwrap());
        if path == "/mqtt" {
            return self.connection(stream, head).await;
        }
        let Some((status, body)) = self.answer(method, path, &body).await else {
            return;
        };
        if status != 0 {
            let reply = format!(
                "HTTP/1.1 {status} X\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = stream.write_all(reply.as_bytes()).await;
        }
        let _ = stream.shutdown().await;
    }

    /// Status and body, or nothing when the client gets no answer and the connection stays.
    async fn answer(&self, method: &str, path: &str, body: &[u8]) -> Option<(u16, String)> {
        let behavior = self.behavior.lock().unwrap().clone();
        let json = || serde_json::from_slice::<Value>(body).unwrap();
        if method == "PUT"
            && let Some(id) = path.strip_prefix("/api/v1/spaces/nodes/")
        {
            let (id, body) = (id.to_owned(), json());
            self.saw(Seen::Claim {
                id: id.clone(),
                body: body.clone(),
            });
            return Some(behavior.claim.unwrap_or_else(|| {
                let pem = body["publicKey"].as_str().unwrap();
                let key: String = pem.lines().filter(|line| !line.starts_with('-')).collect();
                let key = STANDARD.decode(key).unwrap();
                self.keys.lock().unwrap().insert(id, key);
                (204, String::new())
            }));
        }
        if path.starts_with("/api/v1/env?") {
            self.saw(Seen::Env(path.to_owned()));
            if behavior.silent_env {
                std::future::pending::<()>().await;
            }
            return Some(
                behavior
                    .env
                    .unwrap_or_else(|| (200, self.env().to_string())),
            );
        }
        if let Some(rest) = path.strip_prefix("/auth/node/") {
            let (id, step) = rest.split_once('/').unwrap();
            if step == "challenge" {
                self.saw(Seen::Challenge);
                return Some(
                    behavior
                        .challenge
                        .unwrap_or_else(|| (200, self.challenge(id).to_string())),
                );
            }
            let body = json();
            let response = STANDARD.decode(body["response"].as_str().unwrap());
            assert_eq!(response.unwrap(), *self.secret.lock().unwrap());
            self.saw(Seen::Password(body));
            return Some(
                behavior
                    .password
                    .unwrap_or_else(|| (201, password(id).to_string())),
            );
        }
        Some((404, String::new()))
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

    /// A new secret, for the key of this claim only.
    fn challenge(&self, claim_id: &str) -> Value {
        let secret = Uuid::new_v4().to_string().into_bytes();
        let key = PublicEncryptingKey::from_der(&self.keys.lock().unwrap()[claim_id]).unwrap();
        let key = OaepPublicEncryptingKey::new(key).unwrap();
        let mut out = vec![0; key.ciphertext_size()];
        let encrypted = key
            .encrypt(&OAEP_SHA1_MGF1SHA1, &secret, &mut out, None)
            .unwrap();
        let challenge = json!({"challenge": STANDARD.encode(encrypted)});
        *self.secret.lock().unwrap() = secret;
        challenge
    }
}

fn password(claim_id: &str) -> Value {
    let topics: Vec<Value> = TOPICS
        .iter()
        .map(|name| json!({"name": name, "topic": format!("/agent/#{{claim_id}}/{name}")}))
        .chain([json!({"name": "something-new", "topic": "/x"})])
        .collect();
    json!({"clientID": claim_id, "username": "user", "password": "pass", "topics": topics})
}
