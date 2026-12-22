// SPDX-License-Identifier: GPL-3.0-or-later

//! Names of registries and of what is in them.
//!
//! The errors here do not repeat what they refuse: an administrator may have put a password into an address.

use crate::cause::Cause;
use nd_release::Digest;
use serde::{Deserialize, Serialize};
use std::fmt;
use std::str::FromStr;
use ureq::http::Uri;
use ureq::http::uri::Authority;

#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum BadName {
    #[error("a host must look like 'registry.example.com' or 'registry.example.com:5000'")]
    Host,
    #[error("a repository must look like 'registry.example.com/path/name', in lower case")]
    Repository,
    #[error("a release must be named by a tag or by a digest that starts with 'sha256:'")]
    Reference,
    #[error(
        "a proxy must look like 'http://proxy.example.com:3128'; its login belongs into the file with credentials"
    )]
    Proxy,
}

macro_rules! as_string {
    ($name:ident) => {
        impl TryFrom<String> for $name {
            type Error = BadName;
            fn try_from(text: String) -> Result<Self, BadName> {
                text.parse()
            }
        }
        impl From<$name> for String {
            fn from(name: $name) -> String {
                name.to_string()
            }
        }
        impl fmt::Debug for $name {
            fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
                fmt::Display::fmt(self, f)
            }
        }
    };
}

/// `HOST[:PORT]`, in lower case.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(into = "String", try_from = "String")]
pub struct Host(String);

as_string!(Host);

/// How everybody writes the name of Docker Hub, which has other addresses for its API and its token service.
const DOCKER_HUB: &str = "docker.io";
const DOCKER_HUB_API: &str = "registry-1.docker.io";
const DOCKER_HUB_TOKENS: &str = "auth.docker.io";

impl Host {
    pub(crate) fn is_docker_hub(&self) -> bool {
        self.0 == DOCKER_HUB
    }

    /// Where its API is.
    pub(crate) fn api(&self) -> &str {
        if self.is_docker_hub() {
            DOCKER_HUB_API
        } else {
            &self.0
        }
    }

    pub(crate) fn docker_hub_tokens() -> Host {
        Host(DOCKER_HUB_TOKENS.into())
    }
}

impl FromStr for Host {
    type Err = BadName;

    fn from_str(text: &str) -> Result<Self, BadName> {
        let text = text.to_ascii_lowercase();
        let authority: Authority = text.parse().map_err(|_| BadName::Host)?;
        let host = authority.host();
        let plain = |b: u8| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_');
        let valid = match host.strip_prefix('[').and_then(|h| h.strip_suffix(']')) {
            Some(address) => address.parse::<std::net::Ipv6Addr>().is_ok(),
            None => !host.is_empty() && host.bytes().all(plain),
        };
        let with_port = authority.port_u16().map(|port| format!("{host}:{port}"));
        if !valid || with_port.unwrap_or(host.to_owned()) != text {
            return Err(BadName::Host);
        }
        Ok(match &text[..] {
            "index.docker.io" | DOCKER_HUB_API => Host(DOCKER_HUB.into()),
            _ => Host(text),
        })
    }
}

impl fmt::Display for Host {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// `HOST[:PORT]/PATH`, without a tag.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(into = "String", try_from = "String")]
pub struct Repository {
    pub(crate) host: Host,
    pub(crate) path: String,
}

as_string!(Repository);

impl FromStr for Repository {
    type Err = BadName;

    fn from_str(text: &str) -> Result<Self, BadName> {
        let (host, path) = text.split_once('/').ok_or(BadName::Repository)?;
        // The characters of the distribution specification. A part cannot start with a dot, so none is '..'.
        let valid = |part: &str| {
            part.starts_with(|c: char| c.is_ascii_lowercase() || c.is_ascii_digit())
                && part
                    .bytes()
                    .all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'.' | b'-' | b'_'))
        };
        if path.len() > 255 || !path.split('/').all(valid) {
            return Err(BadName::Repository);
        }
        Ok(Repository {
            host: host.parse()?,
            path: path.to_owned(),
        })
    }
}

impl fmt::Display for Repository {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "{}/{}", self.host, self.path)
    }
}

/// Which release: a tag, or the digest of its index.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(into = "String", try_from = "String")]
pub enum Reference {
    Tag(String),
    Digest(Digest),
}

as_string!(Reference);

impl FromStr for Reference {
    type Err = BadName;

    fn from_str(text: &str) -> Result<Self, BadName> {
        if let Ok(digest) = text.parse() {
            return Ok(Reference::Digest(digest));
        }
        let valid = |(i, b): (usize, u8)| {
            b.is_ascii_alphanumeric() || b == b'_' || i > 0 && matches!(b, b'.' | b'-')
        };
        if text.is_empty() || text.len() > 128 || !text.bytes().enumerate().all(valid) {
            return Err(BadName::Reference);
        }
        Ok(Reference::Tag(text.to_owned()))
    }
}

impl fmt::Display for Reference {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            Reference::Tag(tag) => f.write_str(tag),
            Reference::Digest(digest) => digest.fmt(f),
        }
    }
}

/// `http://HOST[:PORT]` or `https://HOST[:PORT]`.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(into = "String", try_from = "String")]
pub struct Proxy {
    pub(crate) https: bool,
    pub(crate) host: Host,
}

as_string!(Proxy);

impl FromStr for Proxy {
    type Err = BadName;

    fn from_str(text: &str) -> Result<Self, BadName> {
        let (scheme, host) = text.split_once("://").ok_or(BadName::Proxy)?;
        Ok(Proxy {
            https: match scheme {
                "http" => false,
                "https" => true,
                _ => return Err(BadName::Proxy),
            },
            host: host
                .strip_suffix('/')
                .unwrap_or(host)
                .parse()
                .map_err(|_| BadName::Proxy)?,
        })
    }
}

impl fmt::Display for Proxy {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        let scheme = if self.https { "https" } else { "http" };
        write!(f, "{scheme}://{}", self.host)
    }
}

/// Whom a request goes to. Secrets for one origin are never sent to another.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Origin {
    pub https: bool,
    host: String,
    port: u16,
}

impl Origin {
    /// The address must be complete, and must not hold a login.
    pub fn of(uri: &Uri) -> Option<Origin> {
        let https = match uri.scheme_str()? {
            "https" => true,
            "http" => false,
            _ => return None,
        };
        let authority = uri.authority()?;
        if authority.as_str().contains('@') || authority.host().is_empty() {
            return None;
        }
        Some(Origin {
            https,
            host: authority.host().to_ascii_lowercase(),
            port: uri.port_u16().unwrap_or(if https { 443 } else { 80 }),
        })
    }

    pub fn https(host: &Host) -> Option<Origin> {
        Origin::of(&format!("https://{host}/").parse().ok()?)
    }
}

/// Where a redirect leads. One parser decides whom we trust and whom we connect to, so that they cannot disagree.
pub(crate) fn follow(from: &Uri, location: &str) -> Result<Uri, Cause> {
    let scheme = from.scheme_str().unwrap_or_default();
    let authority = from.authority().map_or("", Authority::as_str);
    let complete = if location.starts_with("//") {
        format!("{scheme}:{location}")
    } else if location.starts_with('/') {
        format!("{scheme}://{authority}{location}")
    } else {
        location.to_owned()
    };
    let uri: Uri = complete.parse().map_err(|_| Cause::Redirect)?;
    match Origin::of(&uri) {
        Some(_) => Ok(uri),
        None => Err(Cause::Redirect),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    #[test]
    fn repositories() {
        for (text, api) in [
            ("ghcr.io/netdata/agent", "ghcr.io"),
            ("localhost:5000/a", "localhost:5000"),
            ("[::1]:5000/a.b_c--d/e", "[::1]:5000"),
            ("docker.io/netdata/agent", "registry-1.docker.io"),
        ] {
            let repository: Repository = text.parse().unwrap();
            assert_eq!(repository.to_string(), text);
            assert_eq!(repository.host.api(), api);
        }
        let hub: Repository = "Index.Docker.IO/netdata/agent".parse().unwrap();
        assert_eq!(hub.to_string(), "docker.io/netdata/agent");
        for bad in [
            "",
            "agent",
            "/agent",
            "ghcr.io/",
            "ghcr.io/A",
            "ghcr.io/a//b",
            "ghcr.io/../b",
            "ghcr.io/a/..",
            "ghcr.io/a:tag",
            "ghcr.io/a@sha256:1",
            "ghcr.io/a?b",
            "user:secret@ghcr.io/a",
            "https://ghcr.io/a",
            "ghcr.io:/a",
            "ghcr.io:99999/a",
            "ghcr.io:050/a",
            "gh cr.io/a",
            "[::g]/a",
        ] {
            assert!(bad.parse::<Repository>().is_err(), "{bad}");
        }
    }

    #[test]
    fn references() {
        let digest = Digest::of(b"x").to_string();
        assert!(matches!(digest.parse(), Ok(Reference::Digest(_))));
        for tag in ["stable", "v2.14.0-1-nightly", "_x"] {
            assert_eq!(tag.parse(), Ok(Reference::Tag(tag.into())));
        }
        let long = "a".repeat(129);
        for bad in ["", ".", "..", "-a", "a/b", "a b", "sha256:12", "a?b", &long] {
            assert!(bad.parse::<Reference>().is_err(), "{bad}");
        }
    }

    #[test]
    fn a_refused_name_is_not_repeated() {
        for text in [
            "http://user:secret@proxy:1",
            "user:secret@proxy",
            "socks5://secret",
        ] {
            let error = text.parse::<Proxy>().unwrap_err();
            assert!(!error.to_string().contains("secret"));
        }
        let error = "u:secret@host/a".parse::<Repository>().unwrap_err();
        assert!(!error.to_string().contains("secret"));
    }

    fn origin(text: &str) -> Option<Origin> {
        Origin::of(&text.parse().ok()?)
    }

    #[test]
    fn origins() {
        assert_eq!(origin("https://a/x"), origin("https://A:443/y?z"));
        assert_ne!(origin("https://a/"), origin("http://a:443/"));
        assert_ne!(origin("https://a/"), origin("https://a:444/"));
        assert_ne!(origin("https://a/"), origin("https://a.b/"));
        for bad in ["/x", "ftp://a/", "https://b@a/", "https://a:b@c/"] {
            assert_eq!(origin(bad), None, "{bad}");
        }
    }

    #[test]
    fn redirects() {
        let from: Uri = "https://a:5/v2/x?y".parse().unwrap();
        for (location, to) in [
            ("/z?q", "https://a:5/z?q"),
            ("//b/z", "https://b/z"),
            ("http://c/", "http://c/"),
        ] {
            assert_eq!(follow(&from, location).unwrap().to_string(), to);
        }
        for bad in [
            "",
            "z",
            "?q",
            "ftp://a/",
            "https:///x",
            "https://u:p@a/",
            "https://a b/",
        ] {
            assert_eq!(follow(&from, bad), Err(Cause::Redirect), "{bad}");
        }
    }

    proptest! {
        /// What is checked is what is connected to, however a redirect is written.
        #[test]
        fn a_redirect_has_one_reading(location in "[ -~]{0,60}|(https?:)?//[a-c@:/\\\\?#.\\[\\]%0-9]{0,30}") {
            let from: Uri = "https://a/v2/".parse().unwrap();
            if let Ok(uri) = follow(&from, &location) {
                let again: Uri = uri.to_string().parse().unwrap();
                prop_assert_eq!(Origin::of(&uri), Origin::of(&again));
                prop_assert!(!uri.authority().unwrap().as_str().contains('@'));
            }
        }

        #[test]
        fn names_survive_being_written(text in "[ -~]{0,60}|[a-z.]{1,8}(:[0-9]{1,5})?/[a-z/._-]{1,20}") {
            if let Ok(name) = text.parse::<Repository>() {
                prop_assert_eq!(name.to_string().parse::<Repository>().unwrap(), name);
            }
            if let Ok(name) = text.parse::<Reference>() {
                prop_assert_eq!(name.to_string().parse::<Reference>().unwrap(), name);
            }
        }
    }
}
