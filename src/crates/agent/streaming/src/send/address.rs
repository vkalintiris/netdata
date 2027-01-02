// SPDX-License-Identifier: GPL-3.0-or-later
//! The entries of `destination`: `[tcp:]host[%interface][:port][:SSL]` or the path of a socket, with IPv6 addresses in
//! brackets.

use std::path::{Path, PathBuf};

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Address {
    /// The entry without `:SSL`, as logs and answers show it.
    pub text: String,
    pub tls: bool,
    /// None when the entry has no host, or a number that is not a port.
    pub target: Option<Target>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Target {
    Host {
        host: String,
        /// Limits a link-local address to one network.
        interface: Option<String>,
        port: Option<Port>,
    },
    Socket(PathBuf),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Port {
    Number(u16),
    /// The name of a service, for the database of the system.
    Service(String),
}

impl Port {
    fn parse(text: &str) -> Option<Self> {
        if text.bytes().all(|byte| byte.is_ascii_digit()) {
            return text.parse().ok().map(Self::Number);
        }
        Some(Self::Service(text.to_string()))
    }
}

/// The entries of a list, separated by white space or commas.
pub(crate) fn parse_list(list: &str) -> Vec<Address> {
    list.split(|c: char| c.is_ascii_whitespace() || c == ',')
        .filter(|entry| !entry.is_empty())
        .map(Address::parse)
        .collect()
}

impl Address {
    fn parse(entry: &str) -> Self {
        let (text, tls) = match entry.split_once(":SSL") {
            Some((text, _)) => (text, true),
            None => (entry, false),
        };
        Self {
            text: text.to_string(),
            tls,
            target: Target::parse(text),
        }
    }
    /// The entry with `:SSL`, as in the configuration.
    pub fn full(&self) -> String {
        let suffix = if self.tls { ":SSL" } else { "" };
        format!("{}{suffix}", self.text)
    }
}

impl Target {
    fn parse(text: &str) -> Option<Self> {
        if let Some(path) = text.strip_prefix("unix:") {
            return Some(Self::Socket(path.into()));
        }
        // a path of Unix has no drive, and is one on Windows too, so that the log says that it cannot be used there
        if text.starts_with('/') || Path::new(text).is_absolute() {
            return Some(Self::Socket(text.into()));
        }
        let text = text.strip_prefix("tcp:").unwrap_or(text);
        let (host, rest) = match text.strip_prefix('[') {
            Some(inside) => inside.split_once(']').unwrap_or((inside, "")),
            None => text.split_at(text.find([':', '%']).unwrap_or(text.len())),
        };
        // the scope of an address may also be inside the brackets
        let (host, inner_scope) = match host.split_once('%') {
            Some((host, scope)) => (host, Some(scope)),
            None => (host, None),
        };
        let (scope, port) = match rest.strip_prefix('%') {
            Some(rest) => {
                let (scope, port) = rest.split_once(':').unwrap_or((rest, ""));
                (Some(scope), port)
            }
            None => (inner_scope, rest.strip_prefix(':').unwrap_or("")),
        };
        if host.is_empty() {
            return None;
        }
        Some(Self::Host {
            host: host.to_string(),
            interface: scope.filter(|scope| !scope.is_empty()).map(str::to_string),
            port: match port {
                "" => None,
                port => Some(Port::parse(port)?),
            },
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn host(host: &str, interface: Option<&str>, port: Option<u16>) -> Option<Target> {
        Some(Target::Host {
            host: host.into(),
            interface: interface.map(Into::into),
            port: port.map(Port::Number),
        })
    }

    #[test]
    fn an_entry_names_a_host_or_a_socket() {
        for (text, target) in [
            ("parent", host("parent", None, None)),
            ("parent:1234", host("parent", None, Some(1234))),
            ("tcp:10.0.0.1:1", host("10.0.0.1", None, Some(1))),
            ("[::1]", host("::1", None, None)),
            ("[::1]:80", host("::1", None, Some(80))),
            ("[fe80::1]%eth0:80", host("fe80::1", Some("eth0"), Some(80))),
            ("[fe80::1%eth0]:80", host("fe80::1", Some("eth0"), Some(80))),
            ("name%eth0", host("name", Some("eth0"), None)),
            ("unix:/run/x", Some(Target::Socket("/run/x".into()))),
            ("/run/x", Some(Target::Socket("/run/x".into()))),
            (":80", None),
            ("host:99999", None),
        ] {
            assert_eq!(Target::parse(text), target, "{text}");
        }
        for text in ["parent:netdata", "tcp:[::1]%eth0:netdata"] {
            let Some(Target::Host { port, .. }) = Target::parse(text) else {
                panic!("{text}");
            };
            assert_eq!(port, Some(Port::Service("netdata".into())), "{text}");
        }
    }

    #[test]
    fn a_destination_is_a_list_of_addresses() {
        let list = parse_list(" a:1:SSL, [::1]:2\tb ");
        let shown: Vec<_> = list.iter().map(|a| (a.full(), a.tls)).collect();
        assert_eq!(
            shown,
            [
                ("a:1:SSL".to_string(), true),
                ("[::1]:2".to_string(), false),
                ("b".to_string(), false)
            ]
        );
        assert_eq!(list[0].text, "a:1");
    }
}
