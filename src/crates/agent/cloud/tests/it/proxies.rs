// SPDX-License-Identifier: GPL-3.0-or-later

use std::sync::Arc;

use nd_cloud_test::{FakeCloud, HttpProxy};
use tokio::io::AsyncReadExt;
use tokio::net::TcpListener;
use uuid::Uuid;

use super::*;

#[tokio::test(flavor = "multi_thread")]
async fn claim_and_connection_go_through_the_proxy() {
    let proxy = HttpProxy::start().await;
    let port = proxy.port;
    let mut fake = FakeCloud::start().await;
    let proxied = format!("http://bob:secret@127.0.0.1:{port}");
    let mut daemon = daemon(&fake, |c| c.proxy = Some(proxied.clone()));
    let mut request = Daemon::request(&fake);
    request.proxy = proxied.clone();
    daemon.cloud.claim(&request).await.unwrap();
    daemon.cloud.load_claiming_state().await;
    daemon.run();
    daemon.online(true).await;
    fake.publication("agent-connection").await;

    // the claim, /env, challenge, password and MQTT
    let heads = proxy.requests();
    assert_eq!(heads.len(), 5, "{heads:?}");
    let target = format!("CONNECT 127.0.0.1:{}", fake.port);
    for head in &heads {
        assert!(head.starts_with(&target), "{head}");
        let head = head.to_ascii_lowercase();
        assert!(head.contains("proxy-authorization: basic"), "{head}");
    }
    assert_eq!(daemon.cloud.proxy_label(), "HTTP");
    assert!(!daemon.cloud.state_text().contains("secret"));
    assert!(!daemon.cloud.state_json().contains("secret"));
    daemon.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_proxy_of_a_claim_is_used_at_once() {
    let proxy = HttpProxy::start().await;
    let port = proxy.port;
    let mut fake = FakeCloud::start().await;
    let mut daemon = daemon(&fake, |c| c.proxy = None);
    // it was asked for before there is a claim
    assert_eq!(daemon.cloud.proxy_label(), "none");
    let conf = format!(
        "[global]\n url = {}\n token = t\n proxy = http://127.0.0.1:{port}\n",
        fake.url()
    );
    daemon.put("etc/claim.conf", &conf);
    assert!(daemon.cloud.load_claiming_state().await);
    daemon.run();
    daemon.online(true).await;
    fake.publication("agent-connection").await;
    assert_eq!(proxy.requests().len(), 5);
    assert_eq!(daemon.cloud.proxy_label(), "HTTP");

    // without it after a reload
    *daemon.agent.node_id.lock().unwrap() = Some(Uuid::new_v4());
    let conf = daemon.at("lib/cloud.d/cloud.conf");
    let text = std::fs::read_to_string(&conf).unwrap();
    let without = text.replace(&format!("http://127.0.0.1:{port}"), "none");
    std::fs::write(&conf, without).unwrap();
    let said = daemon.reload().await;
    assert!(said.contains("currently online"), "{said}");
    assert_eq!(proxy.requests().len(), 5);
    assert_eq!(daemon.json()["reconnect-count"], 1);
    assert_eq!(daemon.cloud.proxy_label(), "none");
    daemon.stop().await;
}

#[tokio::test]
async fn a_proxy_that_is_not_understood_fails_the_claim() {
    let mut fake = FakeCloud::start().await;
    let plain = daemon(&fake, |_| {});
    let mut request = Daemon::request(&fake);
    for scheme in ["htp", "sock5", "bogus"] {
        request.proxy = format!("{scheme}://bob:secret@127.0.0.1:1");
        let error = plain.cloud.claim(&request).await.unwrap_err().reason;
        let wanted = format!("unsupported proxy scheme '{scheme}'");
        assert!(error.contains(&wanted), "{error}");
        assert!(!error.contains("secret"), "{error}");
    }

    // the environment's is read the same way
    let from_env = daemon(&fake, |c| {
        c.env = Arc::new(|name| (name == "https_proxy").then(|| "htp://127.0.0.1:1".into()));
    });
    request.proxy = "env".into();
    let error = from_env.cloud.claim(&request).await.unwrap_err().reason;
    assert!(error.contains("unsupported proxy scheme 'htp'"), "{error}");
    assert_eq!(claims(&mut fake), 0);
}

#[tokio::test]
async fn socks_is_socks4_as_for_libcurl() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let version = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        socket.read_u8().await.unwrap()
    });
    let mut fake = FakeCloud::start().await;
    let daemon = daemon(&fake, |_| {});
    let mut request = Daemon::request(&fake);
    request.proxy = format!("socks://127.0.0.1:{port}");
    daemon.cloud.claim(&request).await.unwrap_err();
    assert_eq!(claims(&mut fake), 0);
    let version = nd_test::in_time_async("a connection to the proxy", version);
    assert_eq!(version.await.unwrap(), 4);
}
