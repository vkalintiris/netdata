// SPDX-License-Identifier: GPL-3.0-or-later

//! HTTP requests with the settings of the administrator.
//!
//! Redirects are followed here and not by the HTTP library, because each step decides anew about encryption, the proxy
//! and whether the credentials may go along.

use crate::cause::Cause;
use crate::config::{Inner, NoProxy};
use crate::names::{Origin, follow};
use rustls::crypto::aws_lc_rs;
use std::io::Read;
use std::sync::Arc;
use std::time::{Duration, SystemTime};
use ureq::http::header::{
    ACCEPT, AUTHORIZATION, CONTENT_RANGE, HeaderMap, HeaderName, LOCATION, RANGE, RETRY_AFTER,
};
use ureq::http::{Response, StatusCode, Uri};
use ureq::tls::{Certificate, PemItem, RootCerts, TlsConfig, parse_pem};
use ureq::{Agent, Body, ProxyProtocol};

const USER_AGENT: &str = "nd-fetch";
const MAX_REDIRECTS: usize = 5;
/// The signed addresses to which registries redirect take a few KiB.
const MAX_HEADER_SIZE: usize = 32 << 10;

pub(crate) struct Http {
    direct: Agent,
    proxied: Option<Agent>,
    no_proxy: Vec<NoProxy>,
}

#[derive(Clone, Copy, Default)]
pub(crate) struct Request<'a> {
    pub accept: Option<&'a str>,
    pub authorization: Option<&'a str>,
    /// The first byte wanted, if not all.
    pub from: Option<u64>,
    /// The administrator allows this registry to work without encryption.
    pub plain_http: bool,
}

/// There is nobody to trust, so no connection can succeed.
#[derive(Debug)]
pub struct NoAuthorities;

impl Http {
    pub fn new(settings: &Inner) -> Result<Self, NoAuthorities> {
        let roots = authorities(settings);
        let encrypted = settings.sources.iter().any(|s| !s.source.plain_http);
        if roots.is_empty() && encrypted {
            return Err(NoAuthorities);
        }
        let tls = TlsConfig::builder()
            .root_certs(RootCerts::Specific(Arc::new(roots)))
            // The workspace compiles two of them in, so there is no default.
            .unversioned_rustls_crypto_provider(Arc::new(aws_lc_rs::default_provider()))
            .build();
        let agent = |proxy| -> Agent {
            Agent::config_builder()
                .proxy(proxy)
                .tls_config(tls.clone())
                .user_agent(USER_AGENT)
                .http_status_as_error(false)
                .max_redirects(0)
                .max_redirects_will_error(false)
                .max_response_header_size(MAX_HEADER_SIZE)
                .timeout_resolve(Some(settings.connect_timeout))
                .timeout_connect(Some(settings.connect_timeout))
                .timeout_send_request(Some(settings.stall_timeout))
                .timeout_recv_response(Some(settings.stall_timeout))
                .timeout_per_read(Some(settings.stall_timeout))
                .timeout_per_write(Some(settings.stall_timeout))
                .build()
                .into()
        };
        let proxy = settings.proxy.as_ref().map(|(proxy, login)| {
            let host = proxy.host.to_string();
            let (name, port) = match host.rsplit_once(':') {
                Some((name, port)) if !port.ends_with(']') => (name, port.parse().ok()),
                _ => (&host[..], None),
            };
            let mut builder = ureq::Proxy::builder(match proxy.https {
                true => ProxyProtocol::Https,
                false => ProxyProtocol::Http,
            })
            .host(name);
            if let Some(port) = port {
                builder = builder.port(port);
            }
            if let Some(login) = login {
                builder = builder.username(&login.username).password(&login.password);
            }
            builder
                .build()
                .expect("a checked host makes a valid address")
        });
        Ok(Http {
            direct: agent(None),
            proxied: proxy.map(|proxy| agent(Some(proxy))),
            no_proxy: settings.no_proxy.clone(),
        })
    }

    /// Follows redirects. Any other answer is returned, whatever its status.
    pub fn get(&self, uri: Uri, request: Request) -> Result<Response<Body>, Cause> {
        let home = Origin::of(&uri).ok_or(Cause::Protocol)?;
        let mut authorization = request.authorization;
        let mut uri = uri;
        for _ in 0..=MAX_REDIRECTS {
            let origin = Origin::of(&uri).ok_or(Cause::Redirect)?;
            if !origin.https && !request.plain_http {
                return Err(Cause::Insecure);
            }
            // For good: a stranger must not be able to send us back with a request of its own making.
            if origin != home {
                authorization = None;
            }
            let mut call = self.agent(&uri).get(&uri);
            if let Some(accept) = request.accept {
                call = call.header(ACCEPT, accept);
            }
            if let Some(authorization) = authorization {
                call = call.header(AUTHORIZATION, authorization);
            }
            if let Some(from) = request.from {
                call = call.header(RANGE, format!("bytes={from}-"));
            }
            let response = call.call().map_err(Cause::of)?;
            if !matches!(response.status().as_u16(), 301 | 302 | 303 | 307 | 308) {
                return Ok(response);
            }
            let location = header(response.headers(), LOCATION).ok_or(Cause::Redirect)?;
            uri = follow(&uri, location)?;
        }
        Err(Cause::Redirect)
    }

    fn agent(&self, uri: &Uri) -> &Agent {
        let default = if uri.scheme_str() == Some("http") {
            80
        } else {
            443
        };
        let (host, port) = (uri.host().unwrap_or_default(), uri.port_u16());
        let port = port.unwrap_or(default);
        match &self.proxied {
            Some(proxied) if !self.no_proxy.iter().any(|n| n.matches(host, port)) => proxied,
            _ => &self.direct,
        }
    }
}

fn authorities(settings: &Inner) -> Vec<Certificate<'static>> {
    let mut roots = Vec::new();
    if settings.system_ca {
        // Some systems have broken files next to good ones. What was read counts.
        let system = rustls_native_certs::load_native_certs().certs;
        roots.extend(system.iter().map(|c| Certificate::from_der(c).to_owned()));
    }
    roots.extend(
        parse_pem(settings.ca.as_bytes()).filter_map(|item| match item {
            Ok(PemItem::Certificate(certificate)) => Some(certificate),
            _ => None,
        }),
    );
    roots
}

pub(crate) fn header(headers: &HeaderMap, name: HeaderName) -> Option<&str> {
    headers.get(name)?.to_str().ok()
}

/// Why an answer that is not what was asked for is none. `credentials` tells whether we sent any.
pub(crate) fn refusal(response: &Response<Body>, credentials: bool) -> Cause {
    let status = response.status();
    match status {
        StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => Cause::Denied { credentials },
        StatusCode::NOT_FOUND => Cause::NotFound,
        StatusCode::TOO_MANY_REQUESTS | StatusCode::SERVICE_UNAVAILABLE => {
            let wait = header(response.headers(), RETRY_AFTER)
                .and_then(|text| retry_after(text, SystemTime::now()));
            match wait {
                Some(seconds) => Cause::Busy {
                    status: status.as_u16(),
                    seconds,
                },
                None => Cause::Status(status.as_u16()),
            }
        }
        _ => Cause::Status(status.as_u16()),
    }
}

/// Seconds, or a date.
fn retry_after(text: &str, now: SystemTime) -> Option<u32> {
    let text = text.trim();
    if !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit()) {
        return Some(text.parse().unwrap_or(u32::MAX));
    }
    let wait = httpdate::parse_http_date(text).ok()?.duration_since(now);
    let seconds = wait.unwrap_or(Duration::ZERO).as_secs_f64().ceil();
    Some(seconds as u32)
}

/// Whether the answer to a request for a range is all that follows `from` in a file of this size.
pub(crate) fn is_rest(headers: &HeaderMap, from: u64, size: u64) -> bool {
    match header(headers, CONTENT_RANGE).and_then(content_range) {
        Some((first, last, total)) => {
            first == from && last.checked_add(1) == Some(size) && total.is_none_or(|t| t == size)
        }
        None => false,
    }
}

/// First byte, last byte, and size if it is given.
fn content_range(text: &str) -> Option<(u64, u64, Option<u64>)> {
    let number = |text: &str| match text.bytes().all(|b| b.is_ascii_digit()) {
        true => text.parse().ok(),
        false => None,
    };
    let (range, size) = text.trim().strip_prefix("bytes ")?.split_once('/')?;
    let (first, last) = range.split_once('-')?;
    let size = match size {
        "*" => None,
        size => Some(number(size)?),
    };
    Some((number(first)?, number(last)?, size))
}

/// Reads a small answer into memory.
pub(crate) fn read_all(response: Response<Body>, most: u64) -> Result<Vec<u8>, Cause> {
    let mut data = Vec::new();
    let body = response.into_body();
    if body.content_length().is_some_and(|length| length > most) {
        return Err(Cause::TooLarge);
    }
    body.into_reader()
        .take(most + 1)
        .read_to_end(&mut data)
        .map_err(Cause::of_io)?;
    if data.len() as u64 > most {
        return Err(Cause::TooLarge);
    }
    Ok(data)
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    #[test]
    fn retry_after_has_two_forms() {
        let now = httpdate::parse_http_date("Tue, 22 Dec 2026 10:00:00 GMT").unwrap();
        for (text, seconds) in [
            ("0", Some(0)),
            (" 120 ", Some(120)),
            ("99999999999999999999999", Some(u32::MAX)),
            ("Tue, 22 Dec 2026 10:01:00 GMT", Some(60)),
            ("Tue, 22 Dec 2026 09:00:00 GMT", Some(0)),
            ("-1", None),
            ("+1", None),
            ("1.5", None),
            ("", None),
            ("soon", None),
        ] {
            assert_eq!(retry_after(text, now), seconds, "{text}");
        }
    }

    #[test]
    fn content_ranges() {
        for (text, expected) in [
            ("bytes 5-9/10", Some((5, 9, Some(10)))),
            ("bytes 5-9/*", Some((5, 9, None))),
            ("bytes */10", None),
            ("bytes 5-/10", None),
            ("bytes +5-9/10", None),
            ("5-9/10", None),
            ("bytes 5-99999999999999999999/10", None),
        ] {
            assert_eq!(content_range(text), expected, "{text}");
        }
        let rest = |text: &str| {
            let mut headers = HeaderMap::new();
            headers.insert("content-range", text.parse().unwrap());
            is_rest(&headers, 5, 10)
        };
        assert!(rest("bytes 5-9/10") && rest("bytes 5-9/*"));
        for wrong in [
            "bytes 4-9/10",
            "bytes 6-9/10",
            "bytes 5-8/10",
            "bytes 5-9/11",
        ] {
            assert!(!rest(wrong), "{wrong}");
        }
        assert!(!is_rest(&HeaderMap::new(), 5, 10));
    }

    proptest! {
        #[test]
        fn headers_never_panic(text in "\\PC{0,40}|(bytes )?[0-9*]{0,25}-[0-9*]{0,25}/[0-9*]{0,25}") {
            retry_after(&text, SystemTime::now());
            content_range(&text);
        }
    }
}
