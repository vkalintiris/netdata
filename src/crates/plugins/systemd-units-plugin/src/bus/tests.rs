// SPDX-License-Identifier: GPL-3.0-or-later
//! A false bus, which speaks the authentication by hand.

use super::*;
use futures::StreamExt;
use tokio::net::UnixListener;
use zbus::{Guid, MessageStream};

const GUID: &str = "0123456789abcdef0123456789abcdef";

async fn expect(client: &mut UnixStream, wanted: &[u8]) {
    let mut got = vec![0; wanted.len()];
    client.read_exact(&mut got).await.unwrap();
    assert_eq!(got, wanted);
}

/// Connects to a bus that says `answers` to the two lines of the client, and returns what
/// `connect` did and the first message of the client, if it got so far.
async fn connect_to(answers: [String; 2]) -> (zbus::Result<Connection>, Option<String>) {
    let directory = tempfile::tempdir().unwrap();
    let socket = directory.path().join("bus");
    let listener = UnixListener::bind(&socket).unwrap();
    let bus = tokio::spawn(async move {
        let (mut client, _) = listener.accept().await.unwrap();
        let [first, second] = answers;
        expect(&mut client, b"\0AUTH EXTERNAL\r\n").await;
        client.write_all(first.as_bytes()).await.unwrap();
        if first != "DATA\r\n" {
            return None;
        }
        expect(&mut client, b"DATA\r\n").await;
        client.write_all(second.as_bytes()).await.unwrap();
        expect(&mut client, b"BEGIN\r\n").await;
        let connection = Builder::authenticated_socket(client, Guid::generate())
            .unwrap()
            .p2p()
            .build()
            .await
            .unwrap();
        let message = MessageStream::from(&connection).next().await?.unwrap();
        let header = message.header();
        connection.reply(&header, &":1.1").await.unwrap();
        header.member().map(ToString::to_string)
    });
    let address = format!("unix:path={}", socket.display());
    let connected = tokio::time::timeout(Duration::from_secs(10), connect(&address))
        .await
        .unwrap();
    (connected, bus.await.unwrap())
}

#[tokio::test]
async fn no_identity_is_named_and_hello_comes_first() {
    let (connected, first) = connect_to(["DATA\r\n".into(), format!("OK {GUID}\r\n")]).await;
    let _connection = connected.unwrap();
    assert_eq!(first.as_deref(), Some("Hello"));
}

#[tokio::test]
async fn a_bus_that_refuses_or_babbles_is_an_error() {
    for first in [
        "REJECTED EXTERNAL\r\n".to_string(),
        "x".repeat(2 * LINE_LIMIT),
    ] {
        let (connected, _) = connect_to([first, String::new()]).await;
        assert!(matches!(connected, Err(zbus::Error::Handshake(_))));
    }
}
