// SPDX-License-Identifier: GPL-3.0-or-later

//! Why a registry did not deliver.
//!
//! A [`Cause`] has no text in it that came from the network, a file or the configuration. So whatever a registry or a
//! downloader that was taken over puts into it, no log gets a password, a signed URL or a terminal sequence from it.

use serde::{Deserialize, Serialize};
use std::io;
use ureq::Timeout;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, thiserror::Error)]
#[serde(rename_all = "snake_case")]
pub enum Cause {
    #[error("its name, or that of a host it leads to, cannot be resolved")]
    Resolve,
    #[error("no connection: {}", io::Error::from_raw_os_error(*.0))]
    Connect(i32),
    #[error("no connection within the time limit")]
    ConnectTimeout,
    #[error("the proxy refused the connection{}", .0.map(|s| format!(" with status {s}")).unwrap_or_default())]
    Proxy(Option<u16>),
    #[error("{0}")]
    Certificate(Certificate),
    #[error("the TLS connection failed")]
    Tls,
    #[error("it stopped sending")]
    Stalled,
    #[error("the connection was closed early")]
    Interrupted,
    #[error("it used up its share of the time limit")]
    TooSlow,
    #[error("it answered with status {0}")]
    Status(u16),
    #[error("it answered with status {status} and asks to try again in {seconds} seconds")]
    Busy { status: u16, seconds: u32 },
    #[error("it has no such release or file")]
    NotFound,
    #[error("{}", if *.credentials {
        "it refuses these credentials, or they do not include this repository"
    } else {
        "it needs credentials, or has no such repository"
    })]
    Denied { credentials: bool },
    #[error("it asks for a kind of login that is not supported")]
    Login,
    #[error(
        "it wants the credentials to be sent to a token service on another host: if that is right, name the host in 'token_service'"
    )]
    ForeignTokenService,
    #[error("it leads to an address without encryption")]
    Insecure,
    #[error("it redirects too often, or to an address that is not valid")]
    Redirect,
    #[error("what it sent is larger than allowed")]
    TooLarge,
    #[error("the size of what it sent is wrong")]
    WrongSize,
    #[error("what it sent does not match its digest: it was changed or damaged")]
    Digest,
    #[error("what it has there is not a release of Netdata")]
    NotARelease,
    #[error("its answer is not valid")]
    Protocol,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, thiserror::Error)]
#[serde(rename_all = "snake_case")]
pub enum Certificate {
    #[error(
        "its certificate is not from a trusted authority: if it should be, add the authority with 'ca_file'"
    )]
    Authority,
    #[error("its certificate is for another host")]
    Name,
    #[error("its certificate has expired, or the clock of this system is wrong")]
    Date,
    #[error("its certificate is not valid")]
    Other,
}

impl Cause {
    /// Whether the same request may succeed a little later.
    pub(crate) fn may_pass(self) -> bool {
        match self {
            Cause::Resolve
            | Cause::Connect(_)
            | Cause::ConnectTimeout
            | Cause::Stalled
            | Cause::Interrupted
            | Cause::Busy { .. } => true,
            Cause::Status(status) | Cause::Proxy(Some(status)) => {
                matches!(status, 408 | 429 | 500 | 502 | 503 | 504)
            }
            _ => false,
        }
    }

    pub(crate) fn of(error: ureq::Error) -> Cause {
        match error {
            ureq::Error::Io(e) => Cause::of_io(e),
            ureq::Error::Timeout(Timeout::Resolve | Timeout::Connect) => Cause::ConnectTimeout,
            ureq::Error::Timeout(_) => Cause::Stalled,
            ureq::Error::HostNotFound => Cause::Resolve,
            ureq::Error::ConnectionFailed => Cause::Interrupted,
            // "proxy server responded 407/407" is the only form in which ureq tells the status.
            ureq::Error::ConnectProxyFailed(text) => {
                let number = text.split(|c: char| !c.is_ascii_digit());
                Cause::Proxy(number.filter_map(|n| n.parse().ok()).next())
            }
            ureq::Error::Rustls(e) => Cause::of_tls(&e),
            ureq::Error::Tls(_) | ureq::Error::TlsRequired => Cause::Tls,
            ureq::Error::LargeResponseHeader(..) => Cause::TooLarge,
            _ => Cause::Protocol,
        }
    }

    pub(crate) fn of_io(error: io::Error) -> Cause {
        use io::ErrorKind::*;
        if let Some(inner) = error.get_ref() {
            if let Some(tls) = inner.downcast_ref() {
                return Cause::of_tls(tls);
            }
            if inner.is::<ureq::Error>() {
                return Cause::of(ureq::Error::from(error));
            }
        }
        match (error.kind(), error.raw_os_error()) {
            (UnexpectedEof | ConnectionReset | ConnectionAborted | BrokenPipe, _) => {
                Cause::Interrupted
            }
            (TimedOut | WouldBlock, _) => Cause::Stalled,
            (_, Some(errno)) => Cause::Connect(errno),
            // The standard library gives failed lookups no kind of their own.
            _ if error.to_string().starts_with("failed to lookup") => Cause::Resolve,
            _ => Cause::Protocol,
        }
    }

    fn of_tls(error: &rustls::Error) -> Cause {
        use rustls::CertificateError::*;
        let rustls::Error::InvalidCertificate(reason) = error else {
            return Cause::Tls;
        };
        Cause::Certificate(match reason {
            UnknownIssuer => Certificate::Authority,
            NotValidForName | NotValidForNameContext { .. } => Certificate::Name,
            Expired | ExpiredContext { .. } | NotValidYet | NotValidYetContext { .. } => {
                Certificate::Date
            }
            _ => Certificate::Other,
        })
    }
}
