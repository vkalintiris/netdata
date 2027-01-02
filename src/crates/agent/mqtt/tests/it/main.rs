// SPDX-License-Identifier: GPL-3.0-or-later
//! The clients against servers on the loopback interface.

/// Which certificates are accepted.
mod certificates;
/// The MQTT client: a session, its messages and how it ends.
mod client;
/// The HTTPS client.
mod https;
/// The MQTT client through a proxy.
mod proxies;

use std::ops::Deref;

use nd_cloud_test::{Broker, Identity, TlsServer};
use nd_mqtt::{Client, ConnectError, ConnectParams, Connection, tls};
use rustls::pki_types::CertificateDer;

/// A server, and the configuration of a client for it.
struct Server {
    tls: tls::Config,
    listening: TlsServer,
}

impl Deref for Server {
    type Target = TlsServer;
    fn deref(&self) -> &TlsServer {
        &self.listening
    }
}

impl Server {
    /// The client trusts it.
    async fn start() -> Self {
        let (identity, ca) = Identity::signed(&["localhost"]);
        Self::with(identity, trusting(ca.der())).await
    }

    async fn with(identity: Identity, tls: tls::Config) -> Self {
        Self {
            tls,
            listening: TlsServer::start(identity).await,
        }
    }
}

fn trusting(certificate: &CertificateDer<'static>) -> tls::Config {
    tls::Config::new(
        tls::Verification::Full,
        tls::Roots::Custom(vec![certificate.clone()]),
    )
    .unwrap()
}

async fn within<T>(future: impl Future<Output = T>) -> T {
    tokio::time::timeout(nd_test::LIMIT, future)
        .await
        .expect("the test hangs")
}

fn params(server: &Server) -> ConnectParams<'_> {
    ConnectParams::new("localhost", server.address.port(), "cid", &server.tls)
}

async fn connect(client: &Client, params: &ConnectParams<'_>) -> Result<Connection, ConnectError> {
    client.connect(params, &mut false).await
}

async fn open(client: &Client, server: &Server) -> (Connection, Broker) {
    open_with(client, server, &params(server)).await
}

async fn open_with(
    client: &Client,
    server: &Server,
    params: &ConnectParams<'_>,
) -> (Connection, Broker) {
    let (connection, (broker, _)) = tokio::join!(connect(client, params), Broker::session(server));
    (connection.unwrap(), broker)
}
