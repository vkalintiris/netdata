// SPDX-License-Identifier: GPL-3.0-or-later
//! MQTT 5 over WebSocket over TLS, with proxies, as the Cloud connection uses it.
//!
//! The transport of the ACLK: [`Client`] and [`Connection`] carry MQTT, [`https::request`] does the
//! small HTTPS exchanges that come before it, [`proxy`] reads the proxy setting and tunnels through
//! HTTP and SOCKS5 proxies, [`Backoff`] spaces the reconnects.
//!
//! What to connect to, the credentials, the topics and the meaning of messages belong to the caller.
//! Nothing here reconnects by itself: a [`Connection`] that reports a [`SessionError`] is finished,
//! and [`Event::PingTimeout`] asks the caller to end it.
//! A message from the server with more than 16 MiB of payload ends the connection.
//!
//! ```no_run
//! # async fn run() -> Result<(), Box<dyn std::error::Error>> {
//! use nd_mqtt::{Client, ClientConfig, ConnectParams, Event, tls};
//!
//! let client = Client::new(ClientConfig::default());
//! let tls = tls::Config::new(tls::Verification::Full, tls::Roots::System)?;
//! let mut ipv4_only = false;
//! let params = ConnectParams::new("mqtt.example.com", 443, "client id", &tls);
//! let mut connection = client.connect(&params, &mut ipv4_only).await?;
//! client.subscribe("inbox")?;
//! loop {
//!     if let Event::Message { topic, payload, .. } = connection.next_event().await? {
//!         client.publish(&topic, payload)?;
//!     }
//! }
//! # }
//! ```

#![forbid(unsafe_code)]

mod backoff;
mod client;
pub mod https;
mod mqtt;
pub mod net;
pub mod proxy;
pub mod tls;
pub mod url;
mod ws;

pub use backoff::Backoff;
pub use client::{
    Client, ClientConfig, ConnectError, ConnectParams, Connection, Event, SessionError, Will,
};
pub use mqtt::{PublishError, Stats};
