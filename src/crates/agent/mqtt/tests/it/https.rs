// SPDX-License-Identifier: GPL-3.0-or-later

use std::time::Duration;

use nd_cloud_test::{HttpProxy, read_head};
use nd_mqtt::https::{Error, Method, Request, Response, request};
use nd_mqtt::proxy::{Kind, Proxy};
use nd_mqtt::tls;
use nd_mqtt::url::Url;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use super::*;

/// Serves one request: records it, sends the reply in pieces, then closes or lingers.
async fn serve(server: &Server, body: usize, reply: &[&[u8]], close: bool) -> String {
    let mut stream = server.accept().await.unwrap();
    let mut seen = read_head(&mut stream).await.unwrap();
    let mut payload = vec![0; body];
    stream.read_exact(&mut payload).await.unwrap();
    seen.push_str(std::str::from_utf8(&payload).unwrap());
    for piece in reply {
        stream.write_all(piece).await.unwrap();
        stream.flush().await.unwrap();
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    if close {
        let _ = stream.shutdown().await;
    } else {
        let _ = stream.read_u8().await;
    }
    seen
}

fn url(server: &Server, path: &str) -> Url {
    Url::parse(&format!(
        "https://localhost:{}{path}",
        server.address.port()
    ))
    .unwrap()
}

async fn exchange(
    server: &Server,
    request_: &Request<'_>,
    body: usize,
    reply: &[&[u8]],
    close: bool,
) -> (Result<Response, Error>, String) {
    let client = async { request(request_, &mut false).await };
    let both = async { tokio::join!(client, serve(server, body, reply, close)) };
    within(both).await
}

#[tokio::test]
async fn a_request_goes_out_as_c_writes_it_and_the_body_comes_back() {
    let server = Server::start().await;
    let url = url(&server, "/api/v1/env?x=1");
    let get = Request::get(&url, &server.tls);
    let (response, seen) = exchange(
        &server,
        &get,
        0,
        &[
            b"HTTP/1.1 200 OK\r\nContent-",
            b"Length: 5\r\n\r\nhel",
            b"lo",
        ],
        false,
    )
    .await;
    assert_eq!(
        response.unwrap(),
        Response {
            status: 200,
            body: b"hello".to_vec()
        }
    );
    // the header lines of https_client.c
    assert_eq!(
        seen,
        "GET /api/v1/env?x=1 HTTP/1.1\r\nHost: localhost\r\n\
         User-Agent: Netdata/rocks newhttpclient\r\n\r\n"
    );

    let mut post = get.clone();
    post.method = Method::Post;
    post.body = b"{\"a\":1}";
    let (response, seen) = exchange(
        &server,
        &post,
        7,
        &[
            b"HTTP/1.1 201 Created\r\ntransfer-encoding: chunked\r\n\r\n3\r\nab",
            b"c\r\n0\r\n\r\n",
        ],
        false,
    )
    .await;
    assert_eq!(response.unwrap().body, b"abc");
    assert_eq!(
        seen,
        "POST /api/v1/env?x=1 HTTP/1.1\r\nHost: localhost\r\n\
         User-Agent: Netdata/rocks newhttpclient\r\nContent-Length: 7\r\n\r\n{\"a\":1}"
    );
}

#[tokio::test]
async fn a_broken_response_is_an_error_and_a_whole_one_is_not() {
    let server = Server::start().await;
    let url = url(&server, "/");
    let get = Request::get(&url, &server.tls);

    // complete data followed at once by the close is a response
    let (response, _) = exchange(
        &server,
        &get,
        0,
        &[b"HTTP/1.1 404 Not Found\r\nContent-Length: 1\r\n\r\nx"],
        true,
    )
    .await;
    assert_eq!(response.unwrap().status, 404);

    let cases: [(&[u8], &str); 4] = [
        (
            b"HTTP/1.1 200 OK\r\nContent-Length: 10\r\n\r\nabc",
            "https client read error",
        ),
        (
            b"HTTP/1.1 200 OK\r\nContent-Length: 20000\r\n\r\n",
            "https client read error",
        ),
        (b"nonsense\r\n", "https client parsing of response failed"),
        (b"", "https client read error"),
    ];
    for (reply, message) in cases {
        let large = [reply, &[b'x'; 20000]].concat();
        let reply: &[u8] = if reply.ends_with(b"20000\r\n\r\n") {
            &large
        } else {
            reply
        };
        let (response, _) = exchange(&server, &get, 0, &[reply], true).await;
        assert_eq!(response.unwrap_err().to_string(), message);
    }
}

#[tokio::test]
async fn a_response_that_does_not_end_times_out() {
    let server = Server::start().await;
    let url = url(&server, "/");
    let mut get = Request::get(&url, &server.tls);
    get.timeout = Duration::from_millis(500);
    let silent = async {
        let stream = server.accept().await;
        if let Ok(mut stream) = stream {
            let _ = stream.write_all(b"HTTP/1.1 200 OK\r\n").await;
            let _ = stream.flush().await;
            std::future::pending::<()>().await;
        }
        // on a slow machine the client may be gone before
        std::future::pending().await
    };
    let response = tokio::select! {
        response = async { request(&get, &mut false).await } => response,
        response = silent => response,
    };
    assert_eq!(response.unwrap_err().to_string(), "https client timeout");
}

#[tokio::test]
async fn an_unknown_certificate_is_refused() {
    let server = Server::start().await;
    let url = url(&server, "/");
    let strict = tls::Config::new(tls::Verification::Full, tls::Roots::System).unwrap();
    let get = Request::get(&url, &strict);
    let (response, ()) = tokio::join!(async { request(&get, &mut false).await }, async {
        assert!(server.accept().await.is_err());
    });
    assert_eq!(
        response.unwrap_err().to_string(),
        "TLS certificate verification failed"
    );
}

#[tokio::test]
async fn a_request_goes_through_a_proxy() {
    let server = Server::start().await;
    let url = url(&server, "/");
    let asked = HttpProxy::start().await;
    let proxy = Proxy {
        kind: Kind::Http,
        host: "127.0.0.1".into(),
        port: asked.port,
        credentials: None,
    };
    let mut get = Request::get(&url, &server.tls);
    get.proxy = Some(&proxy);
    let (response, _) = exchange(
        &server,
        &get,
        0,
        &[b"HTTP/1.1 204 No Content\r\n\r\n"],
        false,
    )
    .await;
    assert_eq!(response.unwrap().status, 204);
    let requests = asked.requests();
    assert!(
        matches!(&requests[..], [one] if one.starts_with("CONNECT localhost:")),
        "{requests:?}"
    );
}
