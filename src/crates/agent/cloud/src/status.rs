// SPDX-License-Identifier: GPL-3.0-or-later
//! The reasons shown for the state of the connection, and the status words of the APIs.

use nd_mqtt::{ConnectError, https, net::SocketError};

/// Why the connection is as it is, in words for users. What it is doing is in `state.rs`. The texts are C's, which Cloud
/// may match.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct AclkStatus(pub(crate) &'static str);

impl AclkStatus {
    pub(crate) const fn as_str(self) -> &'static str {
        self.0
    }
}

impl std::fmt::Display for AclkStatus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.0)
    }
}

macro_rules! statuses {
    ($($name:ident = $text:literal,)*) => {
        impl AclkStatus {
            $(pub const $name: Self = Self($text);)*
        }
    };
}

statuses! {
    CONNECTED = "connected",
    OFFLINE = "offline",
    UNREADABLE_CONF = "configuration error, cannot read cloud.conf",
    INVALID_CLOUD_URL = "configuration error, invalid cloud url",
    OLD_PROTOCOL = "can't connect, old protocol not supported",
    NO_PROTOCOL_CAPABILITY = "can't connect, protocol capability not supported",
    INVALID_AUTH_URL = "can't connect, invalid /env auth url",
    NO_TRANSPORT = "can't connect, invalid /env transport idx",
    INVALID_TRANSPORT_URL = "can't connect, invalid /env transport URL",
    NO_WILL_TOPIC = "can't connect, no LWT topic",
    REMOTE_REQUEST = "disconnected, due to remote request",
    PING_TIMEOUT = "disconnected, ping timed out",
    RELOAD = "disconnected, to reload config",
    ENV_NOT_200 = "/env response code is not 200",
    ENV_EMPTY = "/env response is empty",
    ENV_INVALID = "/env response is not JSON",
    CHALLENGE_NOT_200 = "otp challenge response is not http/200",
    CHALLENGE_INVALID = "otp challenge response is invalid",
    CHALLENGE_DECRYPTION = "otp challenge decryption failed",
    PASSWORD_NOT_201 = "otp password response is not http/201",
    PASSWORD_EMPTY = "otp password response is empty",
    PASSWORD_INVALID = "otp password response is not JSON",
}

impl From<&https::Error> for AclkStatus {
    fn from(error: &https::Error) -> Self {
        Self(match error {
            https::Error::Socket(SocketError::ConnectionRefused) => "connection refused",
            https::Error::Socket(SocketError::CannotResolveHostname) => "cannot resolve hostname",
            https::Error::Socket(SocketError::Timeout) => "timeout",
            https::Error::Proxy(_) => "proxy negotiation failed",
            https::Error::ServerName => "cannot set TLS SNI",
            https::Error::Certificate(_) => "TLS certificate verification failed",
            https::Error::HeaderWrite => "https client failed to write http header",
            https::Error::PayloadWrite => "https client failed to write http payload",
            https::Error::Read => "https client read error",
            https::Error::Timeout => "https client timeout",
            https::Error::Parse => "https client parsing of response failed",
        })
    }
}

impl From<&ConnectError> for AclkStatus {
    fn from(error: &ConnectError) -> Self {
        Self(match error {
            ConnectError::Session(e) => e.status(),
            ConnectError::Proxy(_) => "proxy negotiation failed",
            ConnectError::Socket(SocketError::ConnectionRefused) => "connection refused",
            ConnectError::Socket(SocketError::CannotResolveHostname) => "cannot resolve hostname",
            ConnectError::Socket(SocketError::Timeout) => "timeout",
            ConnectError::InvalidParameters(_) => "disconnected, socket error",
        })
    }
}

/// The `status` of the `cloud` object in the APIs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CloudStatus {
    Online,
    Indirect,
    Available,
    Banned,
    Offline,
}

impl CloudStatus {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Online => "online",
            Self::Indirect => "indirect",
            Self::Available => "available",
            Self::Banned => "banned",
            Self::Offline => "offline",
        }
    }
}
