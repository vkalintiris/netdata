//! One `allow ... from` list: a simple pattern matched against the address of a client and, when
//! that decides nothing, against its verified name. Follows `connection_allowed()`.

use std::net::{IpAddr, SocketAddr, ToSocketAddrs};

use nd_text::pattern::Separators;
use nd_text::{PatternMatch, PrefixMode, SimplePattern};

/// A list with its `allow ... by dns` decision. An empty list allows everyone.
#[derive(Debug, Clone, Default)]
pub struct AccessPattern {
    pattern: Option<SimplePattern>,
    allow_dns: bool,
}

impl AccessPattern {
    /// `dns` is the configuration value: `yes`, `no`, anything else is `heuristic`.
    pub fn new(list: &str, dns: &str) -> Self {
        let pattern = SimplePattern::new(list, Separators::Whitespace, PrefixMode::Exact, true);
        let allow_dns = match dns {
            "yes" => true,
            "no" => false,
            _ => pattern.is_potential_name(),
        };
        Self {
            pattern: (!pattern.is_empty()).then_some(pattern),
            allow_dns,
        }
    }

    /// Whether [`Self::allows`] would look the name of this address up.
    pub(crate) fn needs_name(&self, ip: &str) -> bool {
        self.allow_dns
            && self
                .pattern
                .as_ref()
                .is_some_and(|pattern| pattern.check(ip) == PatternMatch::NotMatched)
    }

    /// The IP address is matched first; only when no word matches it is the client's name looked
    /// up (once, cached in `host`) and verified by a forward lookup. This blocks on DNS.
    pub(crate) fn allows(&self, peer: Option<SocketAddr>, ip: &str, host: &mut String) -> bool {
        self.allows_with(
            ip,
            host,
            || peer.and_then(crate::sys::reverse_lookup),
            forward_lookup,
        )
    }

    fn allows_with(
        &self,
        ip: &str,
        host: &mut String,
        reverse: impl FnOnce() -> Option<String>,
        forward: impl FnOnce(&str) -> Option<Vec<IpAddr>>,
    ) -> bool {
        let Some(pattern) = &self.pattern else {
            return true;
        };
        match pattern.check(ip) {
            PatternMatch::Positive => return true,
            PatternMatch::Negative => return false,
            PatternMatch::NotMatched => {}
        }
        if host.is_empty() && self.allow_dns {
            // a failed lookup denies at once, even a list that names UNKNOWN
            let Some(name) = reverse() else {
                tracing::error!("client '{ip}' matches no numeric pattern and cannot be resolved");
                *host = "UNKNOWN".into();
                return false;
            };
            let Some(addresses) = forward(&name) else {
                tracing::error!("cannot validate hostname '{name}' from '{ip}' by resolving it");
                *host = "UNKNOWN".into();
                return false;
            };
            if ip.parse().is_ok_and(|ip| addresses.contains(&ip)) {
                *host = name;
            } else {
                tracing::error!("cannot validate '{ip}' as the address of '{name}'");
                *host = "UNKNOWN".into();
            }
        }
        pattern.matches(host.as_str())
    }
}

fn forward_lookup(name: &str) -> Option<Vec<IpAddr>> {
    let addresses = (name, 0).to_socket_addrs().ok()?;
    Some(addresses.map(|a| a.ip()).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The verdicts of `simple_pattern_matches()` of the C build for these lists.
    #[test]
    fn consecutive_asterisks() {
        let inputs = ["1.2.3.4", "abc", "10.0.0.9", "192.168.7.7", "good"];
        let cases: [(&str, [bool; 5]); 6] = [
            ("**foo", [false; 5]),
            ("**.example.com", [false; 5]),
            ("a**b", [false; 5]),
            ("10.**1", [false; 5]),
            ("192.168.**.1", [false; 5]),
            ("!**bad *", [true; 5]),
        ];
        for (list, expected) in cases {
            let pattern = AccessPattern::new(list, "no");
            let got = inputs.map(|i| pattern.allows(None, i, &mut String::new()));
            assert_eq!(got, expected, "{list}");
        }
    }

    #[test]
    fn only_an_address_that_nothing_matches_needs_its_name() {
        for (list, dns, needs) in [
            ("", "yes", false),
            ("localhost *", "heuristic", false),
            ("10.* 192.168.*", "yes", false),
            ("192.168.*", "yes", true),
            ("192.168.*", "no", false),
            ("!10.* *.lan", "heuristic", false),
            ("*.lan", "heuristic", true),
        ] {
            let list_of = AccessPattern::new(list, dns);
            assert_eq!(list_of.needs_name("10.0.0.1"), needs, "{list}");
        }
    }

    #[test]
    fn names() {
        let list = AccessPattern::new("UNKNOWN *.lan", "yes");
        let address: IpAddr = "10.0.0.1".parse().unwrap();
        // (reverse, forward, allowed, cached name)
        type Case<'a> = (Option<&'a str>, Option<Vec<IpAddr>>, bool, &'a str);
        let cases: [Case; 5] = [
            (Some("a.lan"), Some(vec![address]), true, "a.lan"),
            (Some("a.org"), Some(vec![address]), false, "a.org"),
            // a name that does not lead back is only UNKNOWN
            (Some("a.lan"), Some(vec![]), true, "UNKNOWN"),
            (Some("a.lan"), None, false, "UNKNOWN"),
            (None, None, false, "UNKNOWN"),
        ];
        for (reverse, forward, allowed, cached) in cases {
            let mut host = String::new();
            let got = list.allows_with(
                "10.0.0.1",
                &mut host,
                || reverse.map(String::from),
                |_| forward.clone(),
            );
            assert_eq!((got, host.as_str()), (allowed, cached), "{reverse:?}");
            // the next list sees the cached name and looks nothing up
            let again = list.allows_with("10.0.0.1", &mut host, || None, |_| None);
            assert_eq!(again, cached != "a.org", "{reverse:?}");
        }
    }
}
