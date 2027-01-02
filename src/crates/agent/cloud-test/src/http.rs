// SPDX-License-Identifier: GPL-3.0-or-later

use std::io;
use std::sync::{Arc, Mutex};

use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

/// The head of an HTTP request, with the empty line that ends it. What follows stays in the stream.
pub async fn read_head(stream: &mut (impl AsyncRead + Unpin)) -> io::Result<String> {
    let mut head = Vec::new();
    while !head.ends_with(b"\r\n\r\n") {
        head.push(stream.read_u8().await?);
    }
    Ok(String::from_utf8(head).expect("a head of text"))
}

pub(crate) fn header<'a>(head: &'a str, name: &str) -> Option<&'a str> {
    head.lines().find_map(|line| {
        let (is, value) = line.split_once(':')?;
        is.eq_ignore_ascii_case(name).then_some(value.trim())
    })
}

/// An HTTP proxy for `CONNECT`.
pub struct HttpProxy {
    pub port: u16,
    requests: Arc<Mutex<Vec<String>>>,
}

impl HttpProxy {
    pub async fn start() -> Self {
        Self::answering("HTTP/1.1 200 Connection established\r\n\r\n").await
    }

    /// It gives this answer to each request, and opens the tunnel when the status is 200.
    pub async fn answering(answer: &'static str) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let requests: Arc<Mutex<Vec<String>>> = Arc::default();
        let seen = requests.clone();
        tokio::spawn(async move {
            while let Ok((client, _)) = listener.accept().await {
                tokio::spawn(tunnel(client, answer, seen.clone()));
            }
        });
        Self { port, requests }
    }

    /// The heads of the requests until now.
    pub fn requests(&self) -> Vec<String> {
        self.requests.lock().unwrap().clone()
    }
}

async fn tunnel(
    mut client: TcpStream,
    answer: &str,
    requests: Arc<Mutex<Vec<String>>>,
) -> io::Result<()> {
    let head = read_head(&mut client).await?;
    let target = head.split(' ').nth(1).expect("a target").to_owned();
    requests.lock().unwrap().push(head);
    if !answer.contains(" 200 ") {
        return client.write_all(answer.as_bytes()).await;
    }
    let mut server = TcpStream::connect(target).await?;
    client.write_all(answer.as_bytes()).await?;
    tokio::io::copy_bidirectional(&mut client, &mut server).await?;
    Ok(())
}
