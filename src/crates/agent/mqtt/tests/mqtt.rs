// SPDX-License-Identifier: GPL-3.0-or-later
//! The client against a broker on the loopback interface.

mod common;

use std::time::Duration;

use common::{Broker, Other, Server};
use nd_mqtt::proxy::{Credentials, Kind, Proxy};
use nd_mqtt::{
    Client, ClientConfig, ConnectError, ConnectParams, Connection, Event, PublishError,
    SessionError, Will, tls,
};

const PATIENCE: Duration = Duration::from_secs(30);

async fn within<T>(future: impl Future<Output = T>) -> T {
    tokio::time::timeout(PATIENCE, future)
        .await
        .expect("the test hangs")
}

fn params<'a>(server: &'a Server) -> ConnectParams<'a> {
    ConnectParams::new("localhost", server.address.port(), "cid", &server.tls)
}

async fn connect(client: &Client, params: &ConnectParams<'_>) -> Result<Connection, ConnectError> {
    client.connect(params, &mut false).await
}

async fn open(client: &Client, server: &Server) -> (Connection, Broker) {
    let params = params(server);
    let (connection, (broker, _)) = tokio::join!(connect(client, &params), Broker::session(server));
    (connection.unwrap(), broker)
}

fn session_error(result: Result<Connection, ConnectError>) -> SessionError {
    match result {
        Err(ConnectError::Session(error)) => error,
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn a_whole_session() {
    within(async {
        let server = Server::new().await;
        let client = Client::new(ClientConfig::default());
        let mut params = params(&server);
        params.username = Some("user");
        params.password = Some("pw");
        params.will = Some(Will {
            topic: "w/t",
            payload: b"bye",
        });
        assert_eq!(client.publish("t", "x"), Err(PublishError::Offline));

        let (connection, (mut broker, connect_packet)) =
            tokio::join!(connect(&client, &params), Broker::session(&server));
        let mut connection = connection.unwrap();
        assert!(client.is_connected());
        assert!(!format!("{client:?}").contains("password"));

        // the request of ws_client_add_nonce() and the reference CONNECT of the session tests
        let key = broker
            .request
            .lines()
            .find_map(|l| l.strip_prefix("Sec-WebSocket-Key: "))
            .unwrap();
        assert_eq!(key.len(), 24);
        assert_eq!(
            broker.request,
            format!(
                "GET /mqtt HTTP/1.1\r\nHost: localhost\r\nUpgrade: websocket\r\n\
                 Connection: Upgrade\r\nSec-WebSocket-Key: {key}\r\nOrigin: \r\n\
                 Sec-WebSocket-Protocol: mqtt\r\nSec-WebSocket-Version: 13\r\n\r\n"
            )
        );
        assert_eq!(
            connect_packet,
            b"\x10\x28\x00\x04MQTT\x05\xd6\x00\x3c\x03\x22\xff\xff\x00\x03cid\x00\
              \x00\x03w/t\x00\x03bye\x00\x04user\x00\x02pw"
        );

        client.subscribe("in/box").unwrap();
        assert_eq!(client.set_topic_alias("a/b"), Some(1));
        // published from another task while the connection waits
        let publisher = client.clone();
        let publishing = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(50)).await;
            publisher.publish("a/b", "one").unwrap()
        });

        let server_side = async {
            assert_eq!(
                broker.packet().await,
                b"\x82\x0c\x00\x01\x00\x00\x06in/box\x09"
            );
            assert_eq!(
                broker.packet().await,
                b"\x32\x0e\x00\x03a/b\x00\x02\x03\x23\x00\x01one"
            );
            broker.send(b"\x90\x04\x00\x01\x00\x01").await;
            broker.send(b"\x40\x02\x00\x02").await;
            // one MQTT packet in two frames, with a WebSocket ping in between
            broker.send(b"\x32\x0b\x00\x01t\x00").await;
            broker.frame_out(9, b"hello?").await;
            broker.send(b"\x07\x03\x23\x00\x09hi").await;
            assert_eq!(broker.other().await, Other::Frame(0xa, b"hello?".to_vec()));
            assert_eq!(broker.packet().await, b"\x40\x02\x00\x07");
            broker.send(b"\x30\x08\x00\x00\x03\x23\x00\x09yo").await;
            broker
        };
        let client_side = async {
            let mut events = Vec::new();
            while events.len() < 4 {
                events.push(connection.next_event().await.unwrap());
            }
            events
        };
        let (mut broker, events) = tokio::join!(server_side, client_side);
        assert_eq!(publishing.await.unwrap(), 2);
        assert!(matches!(events[0], Event::SubAck { .. }));
        assert!(matches!(events[1], Event::PubAck { packet_id: 2, .. }));
        for (event, payload, qos) in [(&events[2], "hi", 1), (&events[3], "yo", 0)] {
            assert_eq!(
                *event,
                Event::Message {
                    topic: "t".into(),
                    payload: payload.into(),
                    qos
                }
            );
        }

        let stats = client.stats();
        assert_eq!(stats.packets_waiting_puback, 0);
        assert_eq!(stats.rx_messages_rcvd, 5);
        assert_eq!(stats.tx_messages_sent, 4);
        assert_eq!(stats.tx_messages_queued, 0);
        assert!(stats.bytes_tx > 200 && stats.bytes_rx > 100);
        client.reset_byte_counters();
        assert_eq!(client.stats().bytes_tx, 0);

        let server_side = async {
            assert_eq!(broker.packet().await, b"\xe0\x00");
            assert_eq!(broker.other().await, Other::Frame(8, vec![3, 232]));
            assert_eq!(broker.other().await, Other::End);
        };
        tokio::join!(connection.disconnect(Duration::from_secs(4)), server_side);
        assert!(!client.is_connected());
        assert_eq!(client.publish("t", "x"), Err(PublishError::Offline));
    })
    .await;
}

#[tokio::test]
async fn large_messages_both_ways() {
    within(async {
        let server = Server::new().await;
        let client = Client::new(ClientConfig::default());
        let (mut connection, mut broker) = open(&client, &server).await;
        let payload: Vec<u8> = (0..3_000_000u32).map(|i| i as u8).collect();
        for _ in 0..3 {
            client.publish("big", payload.clone()).unwrap();
        }
        // remaining length of a publish of this payload
        let remaining = 2 + 3 + 2 + 1 + payload.len();
        assert_eq!(remaining, 3_000_008);
        let server_side = async {
            for id in 1..=3u8 {
                let packet = broker.packet().await;
                assert_eq!(packet[..5], [0x32, 0xc8, 0x8d, 0xb7, 0x01]);
                assert_eq!(packet[5..13], [0, 3, b'b', b'i', b'g', 0, id, 0]);
                assert_eq!(packet[13..], payload[..]);
            }
            let mut back = vec![0x30, 0xc6, 0x8d, 0xb7, 0x01, 0, 3, b'b', b'i', b'g', 0];
            back.extend_from_slice(&payload);
            broker.send(&back).await;
            broker
        };
        let (_broker, event) = tokio::join!(server_side, connection.next_event());
        let Ok(Event::Message { payload: back, .. }) = event else {
            panic!("{event:?}");
        };
        assert_eq!(back, payload);
    })
    .await;
}

#[tokio::test]
async fn an_unanswered_ping() {
    within(async {
        let server = Server::new().await;
        let client = Client::new(ClientConfig {
            ping_timeout: Duration::from_millis(500),
            ..ClientConfig::default()
        });
        let mut params = params(&server);
        params.keepalive = 1;
        let (connection, (mut broker, _)) =
            tokio::join!(connect(&client, &params), Broker::session(&server));
        let mut connection = connection.unwrap();
        let start = std::time::Instant::now();

        let server_side = async {
            // the first ping is answered, the second is not
            assert_eq!(broker.packet().await, b"\xc0\x00");
            broker.send(b"\xd0\x00").await;
            assert_eq!(broker.packet().await, b"\xc0\x00");
            broker
        };
        let client_side = async {
            let first = connection.next_event().await.unwrap();
            assert!(matches!(first, Event::PingResp { .. }), "{first:?}");
            connection.next_event().await.unwrap()
        };
        let (mut broker, event) = tokio::join!(server_side, client_side);
        assert_eq!(event, Event::PingTimeout);
        assert!(start.elapsed() >= Duration::from_millis(1900));

        // the connection still works: a goodbye is published, acknowledged and waited for, as
        // aclk_graceful_disconnect() does
        let id = client.publish("t", "goodbye").unwrap();
        let server_side = async {
            broker.packet().await;
            let [high, low] = id.to_be_bytes();
            broker.send(&[0x40, 2, high, low]).await;
            broker.send(b"\x30\x06\x00\x01t\x00ok").await;
        };
        let client_side = async {
            let acked = connection.next_event().await.unwrap();
            assert!(
                matches!(acked, Event::PubAck { packet_id, .. } if packet_id == id),
                "{acked:?}"
            );
            connection.next_event().await.unwrap()
        };
        let ((), message) = tokio::join!(server_side, client_side);
        assert!(matches!(message, Event::Message { .. }), "{message:?}");

        let server_side = async {
            assert_eq!(broker.packet().await, b"\xe0\x00");
        };
        tokio::join!(connection.disconnect(Duration::from_secs(4)), server_side);
    })
    .await;
}

#[tokio::test]
async fn a_server_that_disconnects_and_does_not_close_times_out() {
    within(async {
        let server = Server::new().await;
        let client = Client::new(ClientConfig {
            ping_timeout: Duration::from_millis(300),
            ..ClientConfig::default()
        });
        let mut params = params(&server);
        params.keepalive = 1;
        let (connection, (mut broker, _)) =
            tokio::join!(connect(&client, &params), Broker::session(&server));
        let mut connection = connection.unwrap();
        broker.send(b"\xe0\x00").await;
        assert_eq!(
            connection.next_event().await,
            Ok(Event::ServerDisconnect { reason: 0 })
        );
        assert_eq!(connection.next_event().await, Ok(Event::PingTimeout));
    })
    .await;
}

#[tokio::test]
async fn the_ways_a_session_ends() {
    within(async {
        let server = Server::new().await;
        let client = Client::new(ClientConfig::default());

        // a WebSocket close
        let (mut connection, mut broker) = open(&client, &server).await;
        broker.frame_out(8, &[3, 233]).await;
        let error = connection.next_event().await.unwrap_err();
        assert_eq!(error, SessionError::RemoteClosed);
        assert_eq!(error.status(), "disconnected, closed by remote end");
        assert_eq!(
            connection.next_event().await,
            Err(SessionError::RemoteClosed)
        );
        assert!(!client.is_connected());

        // TCP closed without a TLS close_notify
        let (mut connection, broker) = open(&client, &server).await;
        drop(broker);
        let error = connection.next_event().await.unwrap_err();
        assert_eq!(error.status(), "disconnected, socket error");

        // the server's DISCONNECT is reported, the close ends it
        let (mut connection, mut broker) = open(&client, &server).await;
        broker.send(b"\xe0\x01\x8e").await;
        assert_eq!(
            connection.next_event().await,
            Ok(Event::ServerDisconnect { reason: 0x8e })
        );
        broker.send(b"\xff\xff").await;
        broker.frame_out(8, b"").await;
        assert_eq!(
            connection.next_event().await,
            Err(SessionError::RemoteClosed)
        );

        // an MQTT violation
        let (mut connection, mut broker) = open(&client, &server).await;
        broker.send(b"\x40\x02\x00\x63").await;
        let error = connection.next_event().await.unwrap_err();
        assert_eq!(error.status(), "disconnected, MQTT protocol error");

        // a WebSocket violation
        let (mut connection, mut broker) = open(&client, &server).await;
        broker.frame_out(0, b"").await;
        let error = connection.next_event().await.unwrap_err();
        assert_eq!(error.status(), "disconnected, WebSockets protocol error");

        // a packet that cannot fit
        let (mut connection, mut broker) = open(&client, &server).await;
        broker.send(b"\x30\xff\xff\xff\x7f").await;
        let error = connection.next_event().await.unwrap_err();
        assert_eq!(error, SessionError::MessageTooBig);
    })
    .await;
}

#[tokio::test]
async fn a_newer_connection_replaces_the_older() {
    within(async {
        let server = Server::new().await;
        let client = Client::new(ClientConfig::default());
        let (mut old, _old_broker) = open(&client, &server).await;
        client.set_topic_alias("t");
        client.publish("t", "1").unwrap();
        let (new, _broker) = open(&client, &server).await;
        let (older, _older_broker) = open(&client, &server).await;
        let (newest, _newest_broker) = open(&client, &server).await;
        // saying goodbye on a replaced connection does not touch the current one
        older.disconnect(Duration::from_secs(1)).await;
        assert!(client.is_connected());
        drop(new);
        let new = newest;
        assert!(matches!(
            old.next_event().await,
            Err(SessionError::Dropped(_))
        ));
        drop(old);
        assert!(client.is_connected());
        assert_eq!(client.stats().packets_waiting_puback, 0);
        drop(new);
        assert!(!client.is_connected());
    })
    .await;
}

#[tokio::test]
async fn refused_attempts() {
    within(async {
        use tokio::io::AsyncWriteExt;

        let server = Server::new().await;
        let client = Client::new(ClientConfig {
            setup_timeout: Duration::from_secs(2),
            ..ClientConfig::default()
        });
        let params = params(&server);

        let server_side = async {
            let mut broker = Broker::accept(&server).await;
            broker.packet().await;
            broker.send(&[0x20, 3, 0, 0x87, 0]).await;
            broker
        };
        let (result, _broker) = tokio::join!(connect(&client, &params), server_side);
        assert_eq!(session_error(result), SessionError::Refused(0x87));

        let server_side = async {
            let mut stream = server.accept().await.unwrap();
            common::read_head(&mut stream).await;
            stream
                .write_all(b"HTTP/1.1 403 Forbidden\r\nServer: edge\r\n\r\n")
                .await
                .unwrap();
            stream
        };
        let (result, _stream) = tokio::join!(connect(&client, &params), server_side);
        assert_eq!(
            session_error(result),
            SessionError::WsProtocol(
                "HTTP return code not 101. Received 403 with msg \"Forbidden\" (server: \"edge\")."
                    .into()
            )
        );

        // no CONNACK
        let server_side = Broker::accept(&server);
        let (result, _broker) = tokio::join!(connect(&client, &params), server_side);
        let error = session_error(result);
        assert_eq!(
            error.status(),
            "disconnected, timed out waiting for CONNACK"
        );
        assert!(!client.is_connected());

        // nothing listening
        let mut closed = params;
        closed.port = 1;
        assert!(matches!(
            connect(&client, &closed).await,
            Err(ConnectError::Socket(_))
        ));
    })
    .await;
}

#[tokio::test]
async fn certificates() {
    async fn attempt(server: &Server, host: &str) -> Result<(), String> {
        let client = Client::new(ClientConfig::default());
        let params = ConnectParams::new(host, server.address.port(), "cid", &server.tls);
        let server_side = async {
            // reading the request gets the client past the handshake
            if let Ok(mut stream) = server.accept().await {
                common::read_head(&mut stream).await;
            }
        };
        let (result, ()) = tokio::join!(connect(&client, &params), server_side);
        match result {
            // the server closed after the handshake: the certificate passed
            Err(ConnectError::Session(SessionError::Dropped(e))) if e.contains("certificate") => {
                Err(e)
            }
            Err(_) => Ok(()),
            Ok(_) => panic!("there is no broker"),
        }
    }

    within(async {
        let system = |verification| tls::Config::new(verification, tls::Roots::System).unwrap();
        let strict = system(tls::Verification::Full);
        let lenient = system(tls::Verification::AllowSelfSigned);

        for ca in [false, true] {
            let server = Server::with(common::self_signed("localhost", ca), strict.clone()).await;
            assert!(attempt(&server, "localhost").await.is_err());
            let server = Server::with(common::self_signed("localhost", ca), lenient.clone()).await;
            assert_eq!(attempt(&server, "localhost").await, Ok(()));
            // also with the wrong name
            let server = Server::with(common::self_signed("other", ca), lenient.clone()).await;
            assert_eq!(attempt(&server, "localhost").await, Ok(()));

            // a self signed certificate in the trust store is trusted, for its name only
            let identity = common::self_signed("localhost", ca);
            let trust = common::trusting(&identity.certificate);
            let server = Server::with(identity, trust).await;
            assert_eq!(attempt(&server, "localhost").await, Ok(()));
            assert!(attempt(&server, "127.0.0.1").await.is_err());
        }

        // signed by a CA: an IP literal needs its own name, an unknown issuer is never accepted
        let server = Server::new().await;
        assert_eq!(attempt(&server, "localhost").await, Ok(()));
        assert!(attempt(&server, "127.0.0.1").await.is_err());
        let (identity, _) = common::signed("localhost");
        let server = Server::with(identity, lenient).await;
        assert!(attempt(&server, "localhost").await.is_err());

        let (identity, ca) = common::signed("elsewhere");
        let trust = tls::Config::new(
            tls::Verification::AllowSelfSigned,
            tls::Roots::Custom(vec![ca]),
        )
        .unwrap();
        let server = Server::with(identity, trust).await;
        assert_eq!(attempt(&server, "localhost").await, Ok(()));
    })
    .await;
}

#[tokio::test]
async fn through_proxies() {
    within(async {
        let server = Server::new().await;
        let port = server.address.port();
        let client = Client::new(ClientConfig::default());
        let credentials = Some(Credentials {
            username: "u".into(),
            password: "p w".to_string().into(),
        });
        let proxy = |kind, port| Proxy {
            kind,
            host: "127.0.0.1".into(),
            port,
            credentials: credentials.clone(),
        };

        let (proxy_port, asked) =
            common::http_proxy(server.address, "HTTP/1.0 200 OK\r\nA: b\r\n\r\n").await;
        let http = proxy(Kind::Http, proxy_port);
        let mut params = params(&server);
        params.proxy = Some(&http);
        let (connection, _broker) =
            tokio::join!(connect(&client, &params), Broker::session(&server));
        connection.unwrap();
        // base64 of "u:p w"
        assert_eq!(
            asked.await.unwrap(),
            format!(
                "CONNECT localhost:{port} HTTP/1.1\r\nHost: localhost\r\n\
                 Proxy-Authorization: Basic dTpwIHc=\r\n\r\n"
            )
        );

        let head = [2, 5, 2, 0, 2];
        for (kind, address) in [
            (Kind::Socks5h, [&[3, 9][..], b"localhost"].concat()),
            (Kind::Socks5, vec![1, 127, 0, 0, 1]),
        ] {
            let (proxy_port, asked) = common::socks5_proxy(server.address).await;
            let socks = proxy(kind, proxy_port);
            let params = ConnectParams {
                proxy: Some(&socks),
                ..params
            };
            let (connection, _broker) =
                tokio::join!(connect(&client, &params), Broker::session(&server));
            connection.unwrap();
            let mut expected = head[1..].to_vec();
            expected.extend([1, 1, b'u', 3, b'p', b' ', b'w', 5, 1, 0]);
            expected.extend(address);
            expected.extend(port.to_be_bytes());
            assert_eq!(asked.await.unwrap(), expected, "{kind:?}");
        }

        let (proxy_port, _asked) = common::http_proxy(
            server.address,
            "HTTP/1.1 407 Proxy Authentication Required\r\n\r\n",
        )
        .await;
        let http = proxy(Kind::Http, proxy_port);
        params.proxy = Some(&http);
        let error = connect(&client, &params).await.unwrap_err();
        assert_eq!(
            error.to_string(),
            "proxy negotiation failed: HTTP proxy CONNECT failed with status 407: \
             HTTP/1.1 407 Proxy Authentication Required"
        );
    })
    .await;
}
