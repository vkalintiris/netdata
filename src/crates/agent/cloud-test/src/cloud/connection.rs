// SPDX-License-Identifier: GPL-3.0-or-later
//! The MQTT connection: every packet is answered as it should be, and the test says what Cloud sends.

use std::collections::HashMap;

use tokio::io::AsyncWriteExt;
use tokio::net::TcpStream;
use tokio::sync::mpsc;
use tokio_rustls::server::TlsStream;

use super::{Mqtt, Order, Seen, Server};
use crate::broker::{Broker, Received};
use crate::protobuf::put_varint;

const CONNECT: u8 = 1;
const PUBLISH: u8 = 3;
const SUBSCRIBE: u8 = 8;
const PINGREQ: u8 = 12;
const DISCONNECT: u8 = 14;

impl Server {
    pub(super) async fn connection(self, mut stream: TlsStream<TcpStream>, request: String) {
        let mode = self.behavior.lock().unwrap().mqtt;
        match mode {
            Mqtt::CloseAfterTls => {
                let _ = stream.shutdown().await;
                return;
            }
            Mqtt::GarbageUpgrade => {
                let _ = stream.write_all(b"SSH-2.0-nonsense\r\n\r\n").await;
                return;
            }
            _ => {}
        }
        let Ok(mut broker) = Broker::upgrade(stream, request).await else {
            return;
        };
        let was_connected = mode != Mqtt::CloseAfterUpgrade && self.talk(&mut broker, mode).await;
        // a TLS close, so that the client sees an end and not a broken socket
        let _ = broker.stream.shutdown().await;
        if was_connected {
            self.saw(Seen::Closed);
        }
    }

    /// Until one of the two ends it. Returns whether there was a CONNECT.
    async fn talk(&self, broker: &mut Broker, mode: Mqtt) -> bool {
        let (sender, mut orders) = mpsc::unbounded_channel();
        *self.orders.lock().unwrap() = Some(sender);
        let mut aliases = HashMap::new();
        let mut packet_id = 0;
        let mut was_connected = false;
        loop {
            let out = tokio::select! {
                received = broker.next() => match received {
                    Some(Received::Packet(packet)) => {
                        let is_connect = packet[0] >> 4 == CONNECT;
                        was_connected |= is_connect;
                        let answer = self.take(&packet, &mut aliases);
                        match mode {
                            Mqtt::CloseAfterConnect if is_connect => return was_connected,
                            Mqtt::GarbageAfterConnect if is_connect => vec![0; 16],
                            Mqtt::Silent if is_connect => Vec::new(),
                            // CONNACK with Maximum Packet Size 700
                            Mqtt::SmallPackets if is_connect => vec![0x20, 8, 0, 0, 5, 0x27, 0, 0, 2, 188],
                            _ => answer,
                        }
                    }
                    Some(Received::Frame(..)) => continue,
                    None => return was_connected,
                },
                order = orders.recv() => match order {
                    Some(Order::Publish(topic, payload)) => {
                        packet_id += 1;
                        publish(&topic, packet_id, &payload)
                    }
                    Some(Order::Close) | None => return was_connected,
                },
            };
            if !out.is_empty() && broker.try_send(&out).await.is_err() {
                return was_connected;
            }
        }
    }

    /// Notes what the packet says, and returns the answer to it.
    fn take(&self, packet: &[u8], aliases: &mut HashMap<Vec<u8>, String>) -> Vec<u8> {
        let (kind, flags) = (packet[0] >> 4, packet[0] & 0x0f);
        let length_ends = packet[1..].iter().position(|byte| byte & 0x80 == 0);
        let mut body = Reader(&packet[length_ends.unwrap() + 2..]);
        match kind {
            CONNECT => {
                self.saw(connect(body));
                vec![0x20, 3, 0, 0, 0]
            }
            PUBLISH => {
                let mut topic = body.text();
                let id = (flags & 0x06 != 0).then(|| body.take(2));
                if let [0x23, alias @ ..] = body.properties() {
                    if topic.is_empty() {
                        topic = aliases[alias].clone();
                    } else {
                        aliases.insert(alias.to_vec(), topic.clone());
                    }
                }
                let payload = body.0.to_vec();
                self.saw(Seen::Publish { topic, payload });
                id.map_or_else(Vec::new, |id| [&[0x40, 2], id].concat())
            }
            SUBSCRIBE => {
                let id = body.take(2);
                body.properties();
                self.saw(Seen::Subscribe(body.text()));
                [&[0x90, 4], id, &[0, 1]].concat()
            }
            PINGREQ => vec![0xd0, 0],
            DISCONNECT => {
                self.saw(Seen::Disconnect);
                Vec::new()
            }
            _ => Vec::new(),
        }
    }
}

fn connect(mut body: Reader<'_>) -> Seen {
    assert_eq!(body.text(), "MQTT");
    let [version, _flags] = *body.take(2) else {
        unreachable!()
    };
    assert_eq!(version, 5);
    let _keepalive = body.take(2);
    body.properties();
    let client_id = body.text();
    let _of_the_will = body.properties();
    let will_topic = body.text();
    let will = body.binary().to_vec();
    Seen::Connect {
        client_id,
        will_topic,
        will,
        username: body.text(),
        password: body.text(),
    }
}

/// With QoS 1, as Cloud sends everything.
fn publish(topic: &str, packet_id: u16, payload: &[u8]) -> Vec<u8> {
    let topic_length = (topic.len() as u16).to_be_bytes();
    let id = packet_id.to_be_bytes();
    let no_properties = [0];
    let body = [
        &topic_length[..],
        topic.as_bytes(),
        &id,
        &no_properties,
        payload,
    ]
    .concat();
    let mut packet = vec![0x32];
    put_varint(&mut packet, body.len() as u64);
    packet.extend(body);
    packet
}

/// The rest of a packet.
struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> &'a [u8] {
        let (taken, rest) = self.0.split_at(n);
        self.0 = rest;
        taken
    }

    fn binary(&mut self) -> &'a [u8] {
        let length = self.take(2).try_into().unwrap();
        self.take(u16::from_be_bytes(length).into())
    }

    fn text(&mut self) -> String {
        String::from_utf8(self.binary().to_vec()).unwrap()
    }

    /// Short property blocks only.
    fn properties(&mut self) -> &'a [u8] {
        let length = self.take(1)[0];
        self.take(length.into())
    }
}
