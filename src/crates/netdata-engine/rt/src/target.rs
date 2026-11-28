//! The dial target, from the parents the agent reports.

use std::net::SocketAddr;

/// What a dial target is made of. The client TLS configuration is built from
/// it only when it is sent, so two equal keys mean an unchanged target and
/// nothing is read or sent again.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TargetKey {
    address: SocketAddr,
    /// Present when the stream to the parent uses TLS.
    tls: Option<TlsKey>,
    /// Compared, never printed: its `Debug` is redacted.
    api_key: netdata_engine_link::ApiKey,
    expect: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct TlsKey {
    server_name: rustls::pki_types::ServerName<'static>,
    trust: netdata_engine_link::TrustPolicy,
}

impl TargetKey {
    fn target(
        &self,
    ) -> Result<netdata_engine_link::DialTarget, netdata_engine_link::TlsConfigError> {
        let tls = match &self.tls {
            None => netdata_engine_link::DialTls::Off,
            Some(tls) => netdata_engine_link::DialTls::On {
                config: netdata_engine_link::client_config(&tls.trust)?,
                server_name: tls.server_name.clone(),
            },
        };

        Ok(netdata_engine_link::DialTarget {
            address: self.address,
            tls,
            api_key: self.api_key.clone(),
            expect: self.expect.clone(),
        })
    }
}

/// What one `Parents` asks of the target.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Wanted {
    /// No parent is connected: the last target stays.
    Keep,
    /// No target, and why.
    Nothing(String),
    Target(TargetKey),
}

/// The target for the parent the agent streams to now.
pub(crate) fn wanted(parents: &netdata_engine_channel::Parents) -> Wanted {
    let Some(parent) = parents.parents.iter().find(|p| p.connected) else {
        return Wanted::Keep;
    };
    let destination = &parent.destination;

    if parent.links == netdata_engine_channel::Links::No {
        return Wanted::Nothing(format!("parent {destination} cannot hand over links"));
    }
    let Some(api_key) = &parents.api_key else {
        return Wanted::Nothing("streaming has no API key".to_string());
    };
    let Some(address) = parent.address.as_deref() else {
        return Wanted::Nothing(format!(
            "parent {destination} is connected without an address"
        ));
    };
    let address: SocketAddr = match address.parse() {
        Ok(address) => address,
        Err(err) => {
            return Wanted::Nothing(format!(
                "the address {address} of parent {destination} does not parse: {err}"
            ));
        }
    };

    let tls = match parent.tls {
        false => None,
        true => {
            let Some(server_name) = server_name(destination) else {
                return Wanted::Nothing(format!("no server name in the destination {destination}"));
            };
            let trust = netdata_engine_link::TrustPolicy {
                verify_certificate: parents.verify_certificate,
                verify_server_name: parents.verify_server_name,
                ca_file: parents.ca_file.clone(),
                ca_path: parents.ca_path.clone(),
            };
            Some(TlsKey { server_name, trust })
        }
    };

    Wanted::Target(TargetKey {
        address,
        tls,
        api_key: netdata_engine_link::ApiKey::new(api_key.expose()),
        expect: parent.machine_guid.as_ref().map(|g| g.to_ascii_lowercase()),
    })
}

/// The host of a streaming destination, `[tcp:]host[%iface][:port]` or
/// `[tcp:][ipv6][:port]`, parsed as the agent parses it.
fn server_name(destination: &str) -> Option<rustls::pki_types::ServerName<'static>> {
    let rest = destination.strip_prefix("tcp:").unwrap_or(destination);
    let host = match rest.strip_prefix('[') {
        Some(bracketed) => bracketed.split(']').next()?,
        None => rest.split([':', '%']).next()?,
    };
    if host.is_empty() {
        return None;
    }

    rustls::pki_types::ServerName::try_from(host.to_owned()).ok()
}

/// Follows the parents and gives the manager a target only when it differs
/// from the last one sent: the manager closes its dialled link on every
/// target it receives.
pub(crate) struct Follow {
    sent: Option<TargetKey>,
    targets: tokio::sync::watch::Sender<Option<netdata_engine_link::DialTarget>>,
}

impl Follow {
    /// Starts with no target, which is what the receiver holds.
    pub(crate) fn new() -> (
        Follow,
        tokio::sync::watch::Receiver<Option<netdata_engine_link::DialTarget>>,
    ) {
        let (targets, receiver) = tokio::sync::watch::channel(None);
        (
            Follow {
                sent: None,
                targets,
            },
            receiver,
        )
    }

    pub(crate) fn on_parents(&mut self, parents: &netdata_engine_channel::Parents) {
        let (key, why_none) = match wanted(parents) {
            Wanted::Keep => return,
            Wanted::Nothing(why) => (None, Some(why)),
            Wanted::Target(key) => (Some(key), None),
        };
        if key == self.sent {
            return;
        }

        let target = match &key {
            None => None,
            Some(key) => match key.target() {
                Ok(target) => Some(target),
                Err(err) => {
                    // Not recorded as sent: the next Parents tries again.
                    tracing::warn!("no link target: the TLS client configuration failed: {err}");
                    if self.sent.is_none() {
                        return;
                    }
                    None
                }
            },
        };

        match (&target, &why_none) {
            (Some(dial), _) => tracing::info!(?dial, "link target changed"),
            (None, Some(why)) => tracing::info!("no link target: {why}"),
            // the failed TLS configuration was logged above
            (None, None) => tracing::info!("no link target"),
        }
        self.sent = target.as_ref().and(key);
        self.targets.send_replace(target);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const GUID: &str = "00000000-0000-4000-8000-00000000fade";
    const KEY: &str = "11111111-2222-3333-4444-555555555555";

    fn parent(connected: bool) -> netdata_engine_channel::Parent {
        netdata_engine_channel::Parent {
            destination: "parent.example:19999".to_string(),
            tls: false,
            connected,
            address: connected.then(|| "127.0.0.1:19999".to_string()),
            links: netdata_engine_channel::Links::Yes,
            machine_guid: Some(GUID.to_uppercase()),
        }
    }

    fn parents(list: Vec<netdata_engine_channel::Parent>) -> netdata_engine_channel::Parents {
        netdata_engine_channel::Parents {
            api_key: Some(netdata_engine_channel::ApiKey::new(KEY)),
            parents: list,
            verify_certificate: true,
            verify_server_name: false,
            ca_file: Some("/nonexistent/ca.pem".into()),
            ca_path: None,
        }
    }

    fn plain_key(expect: Option<&str>) -> TargetKey {
        TargetKey {
            address: "127.0.0.1:19999".parse().unwrap(),
            tls: None,
            api_key: netdata_engine_link::ApiKey::new(KEY),
            expect: expect.map(str::to_owned),
        }
    }

    fn nothing(wanted: Wanted) -> bool {
        matches!(wanted, Wanted::Nothing(_))
    }

    #[test]
    fn target_from_each_kind_of_parents() {
        // the connected parent, by its address, with the GUID in lower case
        let got = wanted(&parents(vec![parent(false), parent(true)]));
        assert_eq!(got, Wanted::Target(plain_key(Some(GUID))));

        // links unknown dials too; an unknown GUID expects nobody
        let mut unknown = parent(true);
        unknown.links = netdata_engine_channel::Links::Unknown;
        unknown.machine_guid = None;
        assert_eq!(
            wanted(&parents(vec![unknown])),
            Wanted::Target(plain_key(None))
        );

        // TLS as the stream uses it, the server name from the destination
        let mut tls = parent(true);
        tls.tls = true;
        let expected = TargetKey {
            tls: Some(TlsKey {
                server_name: rustls::pki_types::ServerName::try_from("parent.example").unwrap(),
                trust: netdata_engine_link::TrustPolicy {
                    verify_certificate: true,
                    verify_server_name: false,
                    ca_file: Some("/nonexistent/ca.pem".into()),
                    ca_path: None,
                },
            }),
            ..plain_key(Some(GUID))
        };
        assert_eq!(wanted(&parents(vec![tls])), Wanted::Target(expected));

        // no connected parent: the last target stays
        assert_eq!(wanted(&parents(vec![parent(false)])), Wanted::Keep);
        assert_eq!(wanted(&parents(vec![])), Wanted::Keep);

        // a parent that cannot hand over links, no key, a bad address: none
        let mut no_links = parent(true);
        no_links.links = netdata_engine_channel::Links::No;
        assert!(nothing(wanted(&parents(vec![no_links]))));

        let mut no_key = parents(vec![parent(true)]);
        no_key.api_key = None;
        assert!(nothing(wanted(&no_key)));

        let mut bad_address = parent(true);
        bad_address.address = Some("not an address".to_string());
        assert!(nothing(wanted(&parents(vec![bad_address]))));

        let mut no_address = parent(true);
        no_address.address = None;
        assert!(nothing(wanted(&parents(vec![no_address]))));
    }

    #[test]
    fn server_name_is_the_host_of_the_destination() {
        let name = |d: &str| server_name(d).map(|n| n.to_str().into_owned());

        assert_eq!(
            name("parent.example:19999").as_deref(),
            Some("parent.example")
        );
        assert_eq!(name("parent.example").as_deref(), Some("parent.example"));
        assert_eq!(name("tcp:10.0.0.1:19999").as_deref(), Some("10.0.0.1"));
        assert_eq!(name("[::1]:19999").as_deref(), Some("::1"));
        assert_eq!(
            name("parent.example%eth0:19999").as_deref(),
            Some("parent.example")
        );
        assert_eq!(name(":19999"), None);
        assert_eq!(name("[]:19999"), None);
    }

    // The manager closes its dialled link on every target it receives, so an
    // unchanged target must not reach it.
    #[tokio::test]
    async fn an_unchanged_target_is_not_sent_again() {
        let (mut follow, mut targets) = Follow::new();
        let connected = parents(vec![parent(true)]);

        follow.on_parents(&connected);
        assert!(targets.has_changed().unwrap());
        let sent = targets.borrow_and_update().clone().unwrap();
        assert_eq!(sent.address, "127.0.0.1:19999".parse().unwrap());
        assert_eq!(sent.expect.as_deref(), Some(GUID));

        // the same parents again, the parent disconnected, and back
        follow.on_parents(&connected);
        follow.on_parents(&parents(vec![parent(false)]));
        follow.on_parents(&connected);
        assert!(!targets.has_changed().unwrap());

        // the links answer flipping between yes and unknown changes nothing
        let mut unknown = parent(true);
        unknown.links = netdata_engine_channel::Links::Unknown;
        follow.on_parents(&parents(vec![unknown]));
        assert!(!targets.has_changed().unwrap());

        // another address is a new target
        let mut moved = parent(true);
        moved.address = Some("127.0.0.1:20000".to_string());
        follow.on_parents(&parents(vec![moved]));
        assert!(targets.has_changed().unwrap());
        targets.borrow_and_update();

        // no target, once; not again
        let mut no_links = parent(true);
        no_links.links = netdata_engine_channel::Links::No;
        follow.on_parents(&parents(vec![no_links.clone()]));
        assert!(targets.has_changed().unwrap());
        assert!(targets.borrow_and_update().is_none());
        follow.on_parents(&parents(vec![no_links]));
        assert!(!targets.has_changed().unwrap());

        // a TLS target: the client configuration is built and sent
        let mut tls = parent(true);
        tls.tls = true;
        follow.on_parents(&parents(vec![tls.clone()]));
        assert!(targets.has_changed().unwrap());
        let sent = targets.borrow_and_update().clone().unwrap();
        assert!(matches!(sent.tls, netdata_engine_link::DialTls::On { .. }));
        follow.on_parents(&parents(vec![tls]));
        assert!(!targets.has_changed().unwrap());
    }

    #[test]
    fn the_key_is_not_printed() {
        let key = plain_key(Some(GUID));
        let printed = format!("{key:?} {:?}", key.target().unwrap());
        assert!(!printed.contains(KEY), "{printed}");
    }
}
