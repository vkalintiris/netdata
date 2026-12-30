// SPDX-License-Identifier: GPL-3.0-or-later
//! The URL parser the ACLK uses for the Cloud base URL and the URLs `/env` returns
//! (`url_parse` in C). It is not a general URL parser: `[proto://]host[:port][/path]`.

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Url {
    pub(crate) proto: Option<String>,
    pub host: String,
    /// Absent unless given, or implied by `http` or `https`.
    pub port: Option<u16>,
    /// Everything from the first `/`, or `/`.
    pub path: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum UrlError {
    #[error("found :// without protocol specified")]
    NoProtocol,
    #[error("host empty")]
    NoHost,
    #[error("port specified but no port number")]
    NoPort,
    #[error("port # is too long")]
    PortTooLong,
    #[error("port # is out of range")]
    PortOutOfRange,
}

impl Url {
    pub fn parse(url: &str) -> Result<Self, UrlError> {
        let (proto, rest) = match url.split_once("://") {
            Some(("", _)) => return Err(UrlError::NoProtocol),
            Some((proto, rest)) => (Some(proto.to_string()), rest),
            None => (None, url),
        };

        let slash = rest.find('/').unwrap_or(rest.len());
        let (mut host, path) = rest.split_at(slash);
        if host.is_empty() {
            return Err(UrlError::NoHost);
        }

        let mut port = None;
        if let Some((name, digits)) = host.rsplit_once(':') {
            if digits.is_empty() {
                return Err(UrlError::NoPort);
            }
            if digits.len() > 5 {
                return Err(UrlError::PortTooLong);
            }
            if name.is_empty() {
                return Err(UrlError::NoHost);
            }
            host = name;
            let number = u16::try_from(atoi(digits)).map_err(|_| UrlError::PortOutOfRange)?;
            port = Some(number).filter(|p| *p != 0);
        }

        let port = port.or(match proto.as_deref() {
            Some("http") => Some(80),
            Some("https") => Some(443),
            _ => None,
        });

        Ok(Self {
            proto,
            host: host.to_string(),
            port,
            path: if path.is_empty() { "/" } else { path }.to_string(),
        })
    }
}

/// C `atoi` for short strings: leading blanks, a sign, then digits up to the first other byte.
pub(crate) fn atoi(text: &str) -> i64 {
    let text = text.trim_start_matches([' ', '\t', '\n', '\r', '\x0b', '\x0c']);
    let (sign, digits) = match text.as_bytes().first() {
        Some(b'-') => (-1, &text[1..]),
        Some(b'+') => (1, &text[1..]),
        _ => (1, text),
    };
    digits
        .bytes()
        .take_while(u8::is_ascii_digit)
        .fold(0i64, |n, d| {
            n.saturating_mul(10).saturating_add(i64::from(d - b'0'))
        })
        * sign
}

#[cfg(test)]
mod tests {
    use super::*;

    fn url(proto: Option<&str>, host: &str, port: Option<u16>, path: &str) -> Url {
        Url {
            proto: proto.map(str::to_string),
            host: host.into(),
            port,
            path: path.into(),
        }
    }

    // outputs of url_parse() of https_client.c
    #[test]
    fn parses_like_c() {
        assert_eq!(
            Url::parse("https://app.netdata.cloud"),
            Ok(url(Some("https"), "app.netdata.cloud", Some(443), "/"))
        );
        assert_eq!(
            Url::parse("http://h:8080/a/b?c"),
            Ok(url(Some("http"), "h", Some(8080), "/a/b?c"))
        );
        assert_eq!(
            Url::parse("wss://h/mqtt"),
            Ok(url(Some("wss"), "h", None, "/mqtt"))
        );
        assert_eq!(Url::parse("h:abc"), Ok(url(None, "h", None, "/")));
        assert_eq!(
            Url::parse("https://h:0"),
            Ok(url(Some("https"), "h", Some(443), "/"))
        );
        assert_eq!(Url::parse("://h"), Err(UrlError::NoProtocol));
        assert_eq!(Url::parse("https:///x"), Err(UrlError::NoHost));
        assert_eq!(Url::parse("h:"), Err(UrlError::NoPort));
        assert_eq!(Url::parse("h:123456"), Err(UrlError::PortTooLong));
        assert_eq!(Url::parse(":80"), Err(UrlError::NoHost));
        assert_eq!(Url::parse("h:70000"), Err(UrlError::PortOutOfRange));
    }
}
