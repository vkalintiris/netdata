// SPDX-License-Identifier: GPL-3.0-or-later

use std::net::SocketAddr;

use nd_cloud_test::{Broker, HttpProxy};
use nd_mqtt::proxy::{Credentials, Kind, Proxy};
use nd_mqtt::{Client, ClientConfig, ConnectParams};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::task::JoinHandle;

use super::*;

/// A SOCKS5 proxy for one connection, which asks for a user name and a password. Its task returns what the client sent.
async fn socks5_proxy(target: SocketAddr) -> (u16, JoinHandle<Vec<u8>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let task = tokio::spawn(async move {
        let (mut client, _) = listener.accept().await.unwrap();
        let mut seen = vec![0; 4];
        client.read_exact(&mut seen).await.unwrap();
        client.write_all(&[5, 2]).await.unwrap();

        // version, user, password
        seen.push(client.read_u8().await.unwrap());
        for _ in 0..2 {
            let length = client.read_u8().await.unwrap();
            let mut field = vec![0; usize::from(length)];
            client.read_exact(&mut field).await.unwrap();
            seen.push(length);
            seen.extend(field);
        }
        client.write_all(&[1, 0]).await.unwrap();

        let mut head = [0; 4];
        client.read_exact(&mut head).await.unwrap();
        seen.extend(head);
        let rest = match head[3] {
            1 => 4 + 2,
            3 => {
                let length = client.read_u8().await.unwrap();
                seen.push(length);
                usize::from(length) + 2
            }
            _ => 16 + 2,
        };
        let mut address = vec![0; rest];
        client.read_exact(&mut address).await.unwrap();
        seen.extend(address);

        let mut server = TcpStream::connect(target).await.unwrap();
        client
            .write_all(&[5, 0, 0, 1, 0, 0, 0, 0, 0, 0])
            .await
            .unwrap();
        tokio::spawn(async move {
            let _ = tokio::io::copy_bidirectional(&mut client, &mut server).await;
        });
        seen
    });
    (port, task)
}

#[tokio::test]
async fn each_kind_of_proxy_is_asked_in_its_way() {
    within(async {
        let server = Server::start().await;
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

        let answering = HttpProxy::answering("HTTP/1.0 200 OK\r\nA: b\r\n\r\n").await;
        let http = proxy(Kind::Http, answering.port);
        let mut params = params(&server);
        params.proxy = Some(&http);
        let (connection, _broker) =
            tokio::join!(connect(&client, &params), Broker::session(&server));
        connection.unwrap();
        // base64 of "u:p w"
        assert_eq!(
            answering.requests(),
            [format!(
                "CONNECT localhost:{port} HTTP/1.1\r\nHost: localhost\r\n\
                 Proxy-Authorization: Basic dTpwIHc=\r\n\r\n"
            )]
        );

        for (kind, address) in [
            (Kind::Socks5h, [&[3, 9][..], b"localhost"].concat()),
            (Kind::Socks5, vec![1, 127, 0, 0, 1]),
        ] {
            let (proxy_port, asked) = socks5_proxy(server.address).await;
            let socks = proxy(kind, proxy_port);
            let params = ConnectParams {
                proxy: Some(&socks),
                ..params
            };
            let (connection, _broker) =
                tokio::join!(connect(&client, &params), Broker::session(&server));
            connection.unwrap();
            let mut expected = vec![5, 2, 0, 2];
            expected.extend([1, 1, b'u', 3, b'p', b' ', b'w', 5, 1, 0]);
            expected.extend(address);
            expected.extend(port.to_be_bytes());
            assert_eq!(asked.await.unwrap(), expected, "{kind:?}");
        }

        let refusing =
            HttpProxy::answering("HTTP/1.1 407 Proxy Authentication Required\r\n\r\n").await;
        let http = proxy(Kind::Http, refusing.port);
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
