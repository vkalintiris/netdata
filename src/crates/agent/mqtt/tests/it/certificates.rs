// SPDX-License-Identifier: GPL-3.0-or-later

use nd_cloud_test::{Identity, read_head};
use nd_mqtt::{Client, ClientConfig, ConnectError, ConnectParams, SessionError, tls};

use super::*;

/// Whether a client that wants to speak with `host` accepts the certificate of the server.
async fn is_accepted(server: &Server, host: &str) -> bool {
    let client = Client::new(ClientConfig::default());
    let params = ConnectParams::new(host, server.address.port(), "cid", &server.tls);
    // the request for the WebSocket comes after the handshake, and then the server is gone
    let gets_a_request = async {
        match server.accept().await {
            Ok(mut stream) => read_head(&mut stream).await.is_ok(),
            Err(_) => false,
        }
    };
    let (result, got_a_request) =
        within(async { tokio::join!(connect(&client, &params), gets_a_request) }).await;
    let error = result.expect_err("there is no broker");
    let is_refused = matches!(&error, ConnectError::Session(SessionError::Dropped(e)) if e.contains("certificate"));
    assert_ne!(got_a_request, is_refused, "{error:?}");
    !is_refused
}

fn system(verification: tls::Verification) -> tls::Config {
    tls::Config::new(verification, tls::Roots::System).unwrap()
}

#[tokio::test]
async fn one_that_signs_itself_must_be_allowed_or_trusted() {
    for is_ca in [false, true] {
        let itself = |name| Identity::self_signed(name, is_ca);
        let server = Server::with(itself("localhost"), system(tls::Verification::Full)).await;
        assert!(!is_accepted(&server, "localhost").await);

        // allowed, also with the wrong name
        for name in ["localhost", "other"] {
            let lenient = system(tls::Verification::AllowSelfSigned);
            let server = Server::with(itself(name), lenient).await;
            assert!(is_accepted(&server, "localhost").await, "{name}");
        }

        // trusted, for its name only
        let identity = itself("localhost");
        let trust = trusting(&identity.certificate);
        let server = Server::with(identity, trust).await;
        assert!(is_accepted(&server, "localhost").await);
        assert!(!is_accepted(&server, "127.0.0.1").await);
    }
}

#[tokio::test]
async fn one_of_a_trusted_ca_is_for_its_names_only() {
    let server = Server::start().await;
    assert!(is_accepted(&server, "localhost").await);
    assert!(!is_accepted(&server, "127.0.0.1").await);
}

#[tokio::test]
async fn where_self_signed_ones_are_allowed_the_ca_counts_and_not_the_name() {
    let (identity, _) = Identity::signed(&["localhost"]);
    let lenient = system(tls::Verification::AllowSelfSigned);
    let server = Server::with(identity, lenient).await;
    assert!(!is_accepted(&server, "localhost").await);

    let (identity, ca) = Identity::signed(&["elsewhere"]);
    let roots = tls::Roots::Custom(vec![ca.der().clone()]);
    let trust = tls::Config::new(tls::Verification::AllowSelfSigned, roots).unwrap();
    let server = Server::with(identity, trust).await;
    assert!(is_accepted(&server, "localhost").await);
}
