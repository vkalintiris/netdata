// SPDX-License-Identifier: GPL-3.0-or-later
//! The `proxy` setting (`aclk_proxy.c`, `aclk_set_proxy`) and the tunnel negotiation with HTTP and
//! SOCKS5 proxies (`aclk_proxy_negotiation_connect` in `aclk_util.c`).

use std::fmt;
use std::net::IpAddr;
use std::time::Duration;

use base64::Engine;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use zeroize::Zeroizing;

use crate::url::atoi;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Http,
    /// The target name is resolved here.
    Socks5,
    /// The proxy resolves the target name.
    Socks5h,
}

impl Kind {
    pub fn scheme(self) -> &'static str {
        match self {
            Kind::Http => "http://",
            Kind::Socks5 => "socks5://",
            Kind::Socks5h => "socks5h://",
        }
    }

    /// Value of the `_aclk_proxy` host label.
    pub fn label(self) -> &'static str {
        match self {
            Kind::Http => "HTTP",
            Kind::Socks5 => "SOCKS5",
            Kind::Socks5h => "SOCKS5H",
        }
    }

    fn default_port(self) -> u16 {
        match self {
            Kind::Http => 8080,
            Kind::Socks5 | Kind::Socks5h => 1080,
        }
    }

    fn of(url: &str) -> Option<Self> {
        let url = url.trim_start_matches(' ');
        [Kind::Socks5, Kind::Socks5h, Kind::Http]
            .into_iter()
            .find(|kind| url.starts_with(kind.scheme()))
    }
}

/// User name and password of a proxy. The password is wiped when dropped.
#[derive(Clone, PartialEq, Eq)]
pub struct Credentials {
    pub username: String,
    pub password: Zeroizing<String>,
}

impl fmt::Debug for Credentials {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Credentials(..)")
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Proxy {
    pub kind: Kind,
    pub host: String,
    pub port: u16,
    pub credentials: Option<Credentials>,
}

/// The proxy setting after it was read: what to use and how to report it.
///
/// C reads it once per process; the caller keeps the value for as long.
#[derive(Debug, Clone)]
pub struct Selection {
    /// `None` connects directly.
    pub proxy: Option<Proxy>,
    display: String,
    censored: Option<String>,
}

impl Selection {
    pub fn direct() -> Self {
        Self {
            proxy: None,
            display: "none".into(),
            censored: None,
        }
    }

    /// Reads a setting value: empty or `none`, `env`, or a proxy URL.
    ///
    /// `source` names where the value came from (`netdata.conf [cloud]`, `cloud.conf`).
    /// `env` looks up an environment variable, for `env`. A value that cannot be used is logged and
    /// means a direct connection.
    pub fn from_setting(value: &str, source: &str, env: impl Fn(&str) -> Option<String>) -> Self {
        if value.is_empty() || value == "none" {
            return Self::direct();
        }

        if value != "env" {
            let Some(kind) = Kind::of(value) else {
                tracing::error!(
                    "Config var \"proxy\" defined but of unknown format. Supported syntax: \
                     \"http://[user:pass@]host:port\" or \"socks5[h]://[user:pass@]host:port\". \
                     Provided Value:\"{}\"",
                    censor(value)
                );
                return Self {
                    censored: Some(censor(value)),
                    ..Self::direct()
                };
            };
            return Self::of(kind, value, source);
        }

        let set = |name: &str| {
            env(name)
                .filter(|v| !v.is_empty())
                .map(|v| (name.to_string(), v))
        };
        let Some((name, url)) = set("http_proxy").or_else(|| set("https_proxy")) else {
            return Self::direct();
        };
        let url = Zeroizing::new(url);
        match Kind::of(&url) {
            Some(kind) => Self::of(kind, &url, &format!("environment variable '{name}'")),
            None => {
                tracing::error!(
                    "Environment var '{name}' defined but of unknown format. Supported syntax: \
                     'http://[user:pass@]host:port' or 'socks5[h]://[user:pass@]host:port'. \
                     Provided Value:\"{}\"",
                    censor(&url)
                );
                Self::direct()
            }
        }
    }

    fn of(kind: Kind, url: &str, source: &str) -> Self {
        let host_start = match url.rfind('@') {
            Some(at) => at + 1,
            None => url.find("://").map_or(0, |at| at + 3),
        };
        let shown = format!(
            "{}{} ({}, from {source})",
            kind.scheme(),
            &url[host_start..],
            if url.contains('@') {
                "with credentials"
            } else {
                "without credentials"
            }
        );
        tracing::info!("ACLK: using {} proxy {shown}", kind.label());
        Self {
            proxy: Some(parse(kind, url)),
            display: shown,
            censored: Some(censor(url)),
        }
    }

    /// `none`, or `<scheme>host:port (with|without credentials, from <source>)`.
    pub fn display(&self) -> &str {
        &self.display
    }

    /// The setting with the credentials masked, when there is something to show.
    pub fn censored(&self) -> Option<&str> {
        self.censored.as_deref()
    }

    /// Value of the `_aclk_proxy` host label.
    pub fn label(&self) -> &'static str {
        self.proxy.as_ref().map_or("none", |p| p.kind.label())
    }
}

/// Splits a proxy URL the way C does: user info ends at the first `@`, user and password at its
/// first `:`, host and port at the first `:` (so no IPv6 literals).
fn parse(kind: Kind, url: &str) -> Proxy {
    let mut rest = url.strip_prefix(kind.scheme()).unwrap_or(url);
    let mut credentials = None;
    if let Some((userinfo, host)) = rest.split_once('@') {
        credentials = userinfo.split_once(':').and_then(|(user, password)| {
            let username = percent_decode(user)?;
            let password = percent_decode(password)?;
            Some(Credentials {
                username: username.to_string(),
                password,
            })
        });
        if credentials.is_none() {
            tracing::error!(
                "Failed to get username and password for proxy. \
                 Will attempt connection without authentication"
            );
        }
        rest = host;
    }

    // an empty host fails when connecting (C dereferences NULL here)
    let (host, port) = rest.split_once(':').unwrap_or((rest, ""));
    let port = u16::try_from(atoi(port))
        .ok()
        .filter(|p| *p != 0)
        .unwrap_or(kind.default_port());

    Proxy {
        kind,
        host: host.to_string(),
        port,
        credentials,
    }
}

/// `url_decode_r` of libnetdata: `+` is a space, escapes must give printable ASCII or complete
/// UTF-8 sequences.
fn percent_decode(text: &str) -> Option<Zeroizing<String>> {
    let input = text.as_bytes();
    let escape = |at: usize| -> Option<u8> {
        match input.get(at..at + 3)? {
            [b'%', high, low] => {
                let high = char::from(*high).to_digit(16)?;
                let low = char::from(*low).to_digit(16)?;
                Some((high * 16 + low) as u8)
            }
            _ => None,
        }
    };

    let mut output = Zeroizing::new(Vec::with_capacity(input.len()));
    let mut at = 0;
    while at < input.len() {
        match input[at] {
            b'%' => {
                let first = escape(at)?;
                if first >= 0x80 {
                    let length = first.leading_ones() as usize;
                    if length < 2 {
                        return None;
                    }
                    output.push(first);
                    at += 3;
                    for _ in 1..length {
                        let next = escape(at).filter(|b| b & 0xc0 == 0x80)?;
                        output.push(next);
                        at += 3;
                    }
                } else {
                    if !(0x20..0x7f).contains(&first) {
                        return None;
                    }
                    output.push(first);
                    at += 3;
                }
                continue;
            }
            b'+' => output.push(b' '),
            byte => output.push(byte),
        }
        at += 1;
    }

    let decoded = std::str::from_utf8(&output).ok()?;
    if decoded.contains(['\u{fffe}', '\u{ffff}']) {
        return None;
    }
    Some(Zeroizing::new(decoded.to_string()))
}

/// Masks everything between the scheme and the last `@` with `X` (`safe_log_proxy_censor`).
pub fn censor(url: &str) -> String {
    let Some(at) = url.rfind('@').filter(|at| *at > 0) else {
        return url.to_string();
    };
    let start = url.find("://").map_or(0, |s| s + 3);
    let mut bytes = url.as_bytes().to_vec();
    if start < at {
        bytes[start..at].fill(b'X');
    }
    String::from_utf8_lossy(&bytes).into_owned()
}

/// Why a proxy did not open the tunnel.
#[derive(Debug, thiserror::Error)]
pub enum ProxyError {
    #[error("proxy I/O failed: {0}")]
    Io(#[from] std::io::Error),
    #[error("proxy negotiation timed out")]
    Timeout,
    #[error("the request to the proxy is too long")]
    RequestTooLong,
    #[error("malformed reply from the proxy")]
    BadReply,
    #[error("HTTP proxy CONNECT failed with status {status}: {line}")]
    HttpStatus { status: u16, line: String },
    #[error("SOCKS5 proxy rejected methods (ver={version:#04x} method={method:#04x})")]
    SocksMethod { version: u8, method: u8 },
    #[error("SOCKS5 proxy requires username/password auth but credentials are missing")]
    SocksNeedsCredentials,
    #[error("SOCKS5 credentials exceed protocol limits")]
    SocksCredentialsTooLong,
    #[error("SOCKS5 auth failed")]
    SocksAuth,
    #[error("SOCKS5 CONNECT failed (rep={0:#04x})")]
    SocksConnect(u8),
    #[error("SOCKS5H target hostname length invalid")]
    SocksHostname,
    #[error("SOCKS5 local DNS resolution failed for the target host")]
    Resolve,
}

/// Asks the proxy, over an already connected stream, for a tunnel to `host:port`. Reads nothing
/// past the reply.
pub async fn negotiate<S>(
    stream: &mut S,
    proxy: &Proxy,
    host: &str,
    port: u16,
    timeout: Duration,
) -> Result<(), ProxyError>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let negotiation = async {
        match proxy.kind {
            Kind::Http => http_connect(stream, proxy, host, port).await,
            Kind::Socks5 | Kind::Socks5h => socks5_connect(stream, proxy, host, port).await,
        }
    };
    tokio::time::timeout(timeout, negotiation)
        .await
        .map_err(|_| ProxyError::Timeout)?
}

const HTTP_LIMIT: usize = 4096;

/// Credentials with an empty user name are not sent.
fn usable_credentials(proxy: &Proxy) -> Option<&Credentials> {
    proxy
        .credentials
        .as_ref()
        .filter(|c| !c.username.is_empty())
}

async fn http_connect<S>(
    stream: &mut S,
    proxy: &Proxy,
    host: &str,
    port: u16,
) -> Result<(), ProxyError>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let mut request = Zeroizing::new(format!(
        "CONNECT {host}:{port} HTTP/1.1\r\nHost: {host}\r\n"
    ));
    if let Some(credentials) = usable_credentials(proxy) {
        let plain = Zeroizing::new(format!(
            "{}:{}",
            credentials.username,
            credentials.password.as_str()
        ));
        let encoded =
            Zeroizing::new(base64::engine::general_purpose::STANDARD.encode(plain.as_bytes()));
        request.push_str("Proxy-Authorization: Basic ");
        request.push_str(&encoded);
        request.push_str("\r\n");
    }
    request.push_str("\r\n");
    if request.len() >= HTTP_LIMIT {
        return Err(ProxyError::RequestTooLong);
    }
    stream.write_all(request.as_bytes()).await?;
    stream.flush().await?;

    // byte by byte, so that nothing of the TLS handshake is consumed
    let mut reply = Vec::new();
    while !reply.ends_with(b"\r\n\r\n") {
        if reply.len() >= HTTP_LIMIT - 1 {
            return Err(ProxyError::BadReply);
        }
        reply.push(stream.read_u8().await?);
    }

    if !(reply.starts_with(b"HTTP/1.1 ") || reply.starts_with(b"HTTP/1.0 "))
        || !reply
            .get(9..12)
            .is_some_and(|c| c.iter().all(u8::is_ascii_digit))
    {
        return Err(ProxyError::BadReply);
    }
    let text = String::from_utf8_lossy(&reply);
    let line = text.split("\r\n").next().unwrap_or_default();
    let status = atoi(line.get(9..).unwrap_or_default());
    if status != 200 {
        return Err(ProxyError::HttpStatus {
            status: u16::try_from(status).unwrap_or(u16::MAX),
            line: line.to_string(),
        });
    }
    Ok(())
}

async fn socks5_connect<S>(
    stream: &mut S,
    proxy: &Proxy,
    host: &str,
    port: u16,
) -> Result<(), ProxyError>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let credentials = usable_credentials(proxy);
    let greeting: &[u8] = match credentials {
        Some(_) => &[5, 2, 0, 2],
        None => &[5, 1, 0],
    };
    stream.write_all(greeting).await?;
    stream.flush().await?;

    let mut reply = [0u8; 2];
    stream.read_exact(&mut reply).await?;
    let [version, method] = reply;
    if version != 5 || method == 0xff {
        return Err(ProxyError::SocksMethod { version, method });
    }

    match method {
        0 => {}
        2 => {
            let credentials = credentials.ok_or(ProxyError::SocksNeedsCredentials)?;
            let (Ok(user), Ok(password)) = (
                u8::try_from(credentials.username.len()),
                u8::try_from(credentials.password.len()),
            ) else {
                return Err(ProxyError::SocksCredentialsTooLong);
            };
            let mut auth = Zeroizing::new(Vec::with_capacity(513));
            auth.extend_from_slice(&[1, user]);
            auth.extend_from_slice(credentials.username.as_bytes());
            auth.push(password);
            auth.extend_from_slice(credentials.password.as_bytes());
            stream.write_all(&auth).await?;
            stream.flush().await?;
            stream.read_exact(&mut reply).await?;
            if reply != [1, 0] {
                return Err(ProxyError::SocksAuth);
            }
        }
        _ => return Err(ProxyError::SocksMethod { version, method }),
    }

    let mut request = vec![5, 1, 0];
    if proxy.kind == Kind::Socks5h {
        let length = u8::try_from(host.len()).map_err(|_| ProxyError::SocksHostname)?;
        if length == 0 {
            return Err(ProxyError::SocksHostname);
        }
        request.extend_from_slice(&[3, length]);
        request.extend_from_slice(host.as_bytes());
    } else {
        match resolve(host).await? {
            IpAddr::V4(address) => {
                request.push(1);
                request.extend_from_slice(&address.octets());
            }
            IpAddr::V6(address) => {
                request.push(4);
                request.extend_from_slice(&address.octets());
            }
        }
    }
    request.extend_from_slice(&port.to_be_bytes());
    stream.write_all(&request).await?;
    stream.flush().await?;

    let mut header = [0u8; 4];
    stream.read_exact(&mut header).await?;
    let [version, status, _, address_type] = header;
    if version != 5 || status != 0 {
        return Err(ProxyError::SocksConnect(status));
    }
    let length = match address_type {
        1 => 4,
        3 => usize::from(stream.read_u8().await?),
        4 => 16,
        _ => return Err(ProxyError::BadReply),
    };
    let mut bound = vec![0; length + 2];
    stream.read_exact(&mut bound).await?;
    Ok(())
}

/// An address for a SOCKS5 request. IPv4 is preferred, some proxies refuse IPv6 targets.
async fn resolve(host: &str) -> Result<IpAddr, ProxyError> {
    if let Ok(address) = host.parse() {
        return Ok(address);
    }
    let addresses: Vec<_> = tokio::net::lookup_host((host, 0))
        .await
        .map_err(|_| ProxyError::Resolve)?
        .map(|a| a.ip())
        .collect();
    addresses
        .iter()
        .find(|a| a.is_ipv4())
        .or(addresses.first())
        .copied()
        .ok_or(ProxyError::Resolve)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(value: &str) -> Selection {
        Selection::from_setting(value, "cloud.conf", |_| None)
    }

    fn credentials(username: &str, password: &str) -> Option<Credentials> {
        Some(Credentials {
            username: username.into(),
            password: Zeroizing::new(password.into()),
        })
    }

    // expected values follow aclk_set_proxy() and aclk_proxy_get_full_display()
    #[test]
    fn settings() {
        for value in ["", "none", "env", "ftp://h:1", "https://h:1"] {
            let selection = read(value);
            assert_eq!(selection.proxy, None, "{value}");
            assert_eq!(selection.display(), "none");
            assert_eq!(selection.label(), "none");
        }

        let selection = read("http://us%40er:p%20a+s@host.example:3128");
        assert_eq!(
            selection.proxy,
            Some(Proxy {
                kind: Kind::Http,
                host: "host.example".into(),
                port: 3128,
                credentials: credentials("us@er", "p a s"),
            })
        );
        assert_eq!(
            selection.display(),
            "http://host.example:3128 (with credentials, from cloud.conf)"
        );
        assert_eq!(
            selection.censored(),
            Some("http://XXXXXXXXXXXXXXX@host.example:3128")
        );
        assert_eq!(selection.label(), "HTTP");

        let cases = [
            ("http://h", Kind::Http, "h", 8080),
            ("socks5://h:0", Kind::Socks5, "h", 1080),
            ("socks5h://h:99999", Kind::Socks5h, "h", 1080),
            ("socks5h://h:12x", Kind::Socks5h, "h", 12),
            ("http://[::1]:80", Kind::Http, "[", 8080),
            ("http://u:p@", Kind::Http, "", 8080),
            (" http://h", Kind::Http, " http", 8080),
        ];
        for (value, kind, host, port) in cases {
            let proxy = read(value).proxy.unwrap();
            assert_eq!(
                (proxy.kind, proxy.host.as_str(), proxy.port),
                (kind, host, port),
                "{value}"
            );
        }
    }

    #[test]
    fn broken_credentials_are_dropped() {
        for value in [
            "http://user@h",
            "http://u:%zz@h",
            "http://u:%01@h",
            "http://u:%c3@h",
        ] {
            let proxy = read(value).proxy.unwrap();
            assert_eq!(proxy.credentials, None, "{value}");
            assert_eq!(proxy.host, "h");
        }
        let proxy = read("http://u:%c3%a9@h").proxy.unwrap();
        assert_eq!(proxy.credentials, credentials("u", "é"));
        // the first '@' ends the user info
        let proxy = read("http://u:a@b@h:1").proxy.unwrap();
        assert_eq!(proxy.credentials, credentials("u", "a"));
        assert_eq!(proxy.host, "b@h");
    }

    #[test]
    fn environment() {
        let env = |name: &str| match name {
            "http_proxy" => Some(String::new()),
            "https_proxy" => Some("socks5h://h:9".to_string()),
            _ => None,
        };
        let selection = Selection::from_setting("env", "cloud.conf", env);
        assert_eq!(
            selection.display(),
            "socks5h://h:9 (without credentials, from environment variable 'https_proxy')"
        );

        // an unusable http_proxy does not fall through to https_proxy
        let env = |name: &str| match name {
            "http_proxy" => Some("h:1".to_string()),
            _ => Some("http://h:2".to_string()),
        };
        assert_eq!(
            Selection::from_setting("env", "cloud.conf", env).proxy,
            None
        );
    }

    fn socks5_without_credentials() -> Proxy {
        Proxy {
            kind: Kind::Socks5h,
            host: "proxy".into(),
            port: 1080,
            credentials: None,
        }
    }

    // the bytes of aclk_socks5_handshake() when no user is configured
    #[tokio::test]
    async fn socks5_without_authentication() {
        let (mut client, mut server) = tokio::io::duplex(256);
        let proxy = socks5_without_credentials();
        let server_side = async {
            let mut greeting = [0; 3];
            server.read_exact(&mut greeting).await.unwrap();
            assert_eq!(greeting, [5, 1, 0]);
            server.write_all(&[5, 0]).await.unwrap();
            let mut request = [0; 8];
            server.read_exact(&mut request).await.unwrap();
            assert_eq!(request, *b"\x05\x01\x00\x03\x01h\x01\xbb");
            server
                .write_all(&[5, 0, 0, 1, 0, 0, 0, 0, 0, 0])
                .await
                .unwrap();
        };
        let patience = Duration::from_secs(10);
        let (result, ()) = tokio::join!(
            negotiate(&mut client, &proxy, "h", 443, patience),
            server_side
        );
        result.unwrap();
    }

    #[tokio::test]
    async fn a_silent_proxy_times_out() {
        let (mut client, _server) = tokio::io::duplex(256);
        let proxy = socks5_without_credentials();
        let result = negotiate(&mut client, &proxy, "h", 443, Duration::from_millis(50)).await;
        assert!(matches!(result, Err(ProxyError::Timeout)), "{result:?}");
    }

    #[test]
    fn censoring() {
        assert_eq!(censor("http://u:p@h"), "http://XXX@h");
        assert_eq!(censor("u:p@h"), "XXX@h");
        assert_eq!(censor("@h"), "@h");
        assert_eq!(censor("http://h"), "http://h");
    }
}
