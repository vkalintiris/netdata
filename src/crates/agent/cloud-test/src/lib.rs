// SPDX-License-Identifier: GPL-3.0-or-later
//! A pretended Netdata Cloud on the loopback interface, for the tests of what connects to it. Its HTTP, WebSocket, MQTT and
//! protobuf are written here by hand, and not taken from the code that they test.
//!
//! - [`FakeCloud`]: claiming, authentication and the connection, as a whole. It does by itself what Cloud does, [`Behavior`]
//!   makes it fail, and the test asks what it saw ([`Seen`]).
//! - [`Broker`]: one MQTT connection that the test answers packet by packet.
//! - [`TlsServer`], [`Identity`]: a server that says what the test wants, and its certificate.
//! - [`HttpProxy`]: a proxy that remembers what it was asked.
//! - [`field_text`], [`field_number`]: messages of Cloud, for which the agent has no encoder.

mod broker;
mod cloud;
mod http;
mod protobuf;
mod tls;

pub use broker::{Broker, Received};
pub use cloud::{Behavior, FakeCloud, Mqtt, Seen, parse_reply, topic};
pub use http::{HttpProxy, read_head};
pub use protobuf::{field_number, field_text};
pub use tls::{Identity, TlsServer};
