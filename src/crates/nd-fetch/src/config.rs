// SPDX-License-Identifier: GPL-3.0-or-later

//! What an administrator can set, and what of it the downloader gets.

use crate::names::{Host, Proxy, Repository};
use base64::Engine;
use base64::prelude::BASE64_STANDARD;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fmt;
use std::fs::File;
use std::io::{self, Read};
use std::net::IpAddr;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// It holds no secrets: logins are in `credentials_file`.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    /// Where releases come from, in the order in which they are tried. A system without access to the internet lists
    /// only its own mirror. All of them must have the same releases; what they deliver is verified in any case.
    pub sources: Vec<Source>,
    /// A file in the format of `docker login`, which only root may be able to read. An entry is for a registry, or for
    /// the repositories below a path, such as `quay.io/example`. It can also hold the login of the proxy, under its
    /// `HOST:PORT`.
    pub credentials_file: Option<PathBuf>,
    pub proxy: Option<Proxy>,
    /// Hosts to reach without the proxy: names, which include their subdomains, addresses, networks such as
    /// `10.0.0.0/8`, or `*`. All but networks may end in `:PORT`.
    pub no_proxy: Vec<String>,
    /// A PEM file with certificate authorities to trust.
    pub ca_file: Option<PathBuf>,
    /// Whether to trust the authorities of the system too.
    pub system_ca: bool,
    /// Seconds to find and connect to a host.
    pub connect_timeout: u64,
    /// Seconds without any data after which a connection is given up.
    pub stall_timeout: u64,
    /// Seconds for everything. What was downloaded by then is used by the next attempt.
    pub total_timeout: u64,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            sources: Vec::new(),
            credentials_file: None,
            proxy: None,
            no_proxy: Vec::new(),
            ca_file: None,
            system_ca: true,
            connect_timeout: 20,
            stall_timeout: 30,
            total_timeout: 3600,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Source {
    pub repository: Repository,
    /// Use HTTP without encryption. Whoever controls the network then sees the credentials for this registry. They
    /// still cannot change a release.
    #[serde(default)]
    pub plain_http: bool,
    /// The host that hands out tokens for this registry, if it is another one. Credentials are sent nowhere else.
    #[serde(default)]
    pub token_service: Option<Host>,
}

#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("no source of releases is configured")]
    NoSource,
    #[error("a time limit must be between one second and one week")]
    Timeout,
    #[error("cannot read {}: {source}", .path.display())]
    Read { path: PathBuf, source: io::Error },
    #[error(
        "{} holds passwords, but others than its owner can use it, or its owner is not root: correct its owner and mode",
        .0.display()
    )]
    NotPrivate(PathBuf),
    #[error("{} is not a valid file with credentials{}", .path.display(), .line.map(|l| format!(": see line {l}")).unwrap_or_default())]
    Credentials { path: PathBuf, line: Option<usize> },
    #[error("entry {0} of 'no_proxy' is neither a host nor a network")]
    NoProxy(usize),
}

const MAX_FILE_SIZE: u64 = 4 << 20;
/// The clock cannot be set to a time that is too far away.
const MAX_TIMEOUT: u64 = 7 * 24 * 3600;

/// A checked configuration with everything the downloader needs, so that it does not have to read any of these files.
#[derive(Clone, Debug)]
pub struct Settings(pub(crate) Inner);

/// Not a public type, because writing it out reveals passwords.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct Inner {
    pub sources: Vec<Registry>,
    pub proxy: Option<(Proxy, Option<Login>)>,
    pub no_proxy: Vec<NoProxy>,
    pub ca: String,
    pub system_ca: bool,
    pub connect_timeout: Duration,
    pub stall_timeout: Duration,
    pub total_timeout: Duration,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct Registry {
    #[serde(flatten)]
    pub source: Source,
    pub login: Option<Login>,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Login {
    pub username: String,
    pub password: String,
}

impl Login {
    /// The value of an Authorization header.
    pub fn basic(&self) -> String {
        let pair = format!("{}:{}", self.username, self.password);
        format!("Basic {}", BASE64_STANDARD.encode(pair))
    }
}

impl fmt::Debug for Login {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("Login(..)")
    }
}

impl Settings {
    /// Reads the files the configuration names. Root does this, because only root can read the credentials.
    pub fn load(config: &Config) -> Result<Self, ConfigError> {
        if config.sources.is_empty() {
            return Err(ConfigError::NoSource);
        }
        let timeouts = [
            config.connect_timeout,
            config.stall_timeout,
            config.total_timeout,
        ];
        if !timeouts.iter().all(|t| (1..=MAX_TIMEOUT).contains(t)) {
            return Err(ConfigError::Timeout);
        }
        let logins = match &config.credentials_file {
            Some(path) => logins(path, &read(path, true)?)?,
            None => Logins::default(),
        };
        let ca = match &config.ca_file {
            Some(path) => String::from_utf8_lossy(&read(path, false)?).into_owned(),
            None => String::new(),
        };
        let no_proxy = config.no_proxy.iter().enumerate();
        Ok(Settings(Inner {
            sources: config
                .sources
                .iter()
                .map(|source| Registry {
                    login: logins.of(&source.repository),
                    source: source.clone(),
                })
                .collect(),
            proxy: config
                .proxy
                .as_ref()
                .map(|proxy| (proxy.clone(), logins.of_host(&proxy.host))),
            no_proxy: no_proxy
                .map(|(i, text)| NoProxy::parse(text).ok_or(ConfigError::NoProxy(i + 1)))
                .collect::<Result<_, _>>()?,
            ca,
            system_ca: config.system_ca,
            connect_timeout: Duration::from_secs(config.connect_timeout),
            stall_timeout: Duration::from_secs(config.stall_timeout),
            total_timeout: Duration::from_secs(config.total_timeout),
        }))
    }
}

fn read(path: &Path, private: bool) -> Result<Vec<u8>, ConfigError> {
    let error = |source| ConfigError::Read {
        path: path.to_owned(),
        source,
    };
    // Opening a FIFO would wait for a writer.
    if !path.metadata().map_err(error)?.is_file() {
        return Err(error(io::Error::other("it is not a file")));
    }
    let file = File::open(path).map_err(error)?;
    let meta = file.metadata().map_err(error)?;
    let owner = rustix::process::geteuid().as_raw();
    if private && (meta.uid() != owner || meta.mode() & 0o077 != 0) {
        return Err(ConfigError::NotPrivate(path.to_owned()));
    }
    let mut data = Vec::new();
    file.take(MAX_FILE_SIZE + 1)
        .read_to_end(&mut data)
        .map_err(error)?;
    if data.len() as u64 > MAX_FILE_SIZE {
        return Err(error(io::ErrorKind::FileTooLarge.into()));
    }
    Ok(data)
}

/// Logins by registry, and by the beginning of the repositories they are for. That is empty for the whole registry.
#[derive(Default)]
struct Logins(BTreeMap<(Host, String), Login>);

impl Logins {
    /// The one whose entry says most about the repository, as containers-auth.json(5) wants it.
    fn of(&self, repository: &Repository) -> Option<Login> {
        let path = &repository.path[..];
        let shorter = path.rmatch_indices('/').map(|(at, _)| &path[..at]);
        [path]
            .into_iter()
            .chain(shorter)
            .chain([""])
            .find_map(|part| {
                let key = (repository.host.clone(), part.to_owned());
                self.0.get(&key).cloned()
            })
    }

    fn of_host(&self, host: &Host) -> Option<Login> {
        self.0.get(&(host.clone(), String::new())).cloned()
    }
}

/// The part of Docker's `config.json` that holds logins. Helper programs are not supported.
fn logins(path: &Path, data: &[u8]) -> Result<Logins, ConfigError> {
    #[derive(Deserialize)]
    struct Auths {
        auths: BTreeMap<String, Auth>,
    }
    #[derive(Deserialize)]
    struct Auth {
        auth: Option<String>,
        username: Option<String>,
        password: Option<String>,
    }
    let bad = |line| ConfigError::Credentials {
        path: path.to_owned(),
        line,
    };
    // Not the message of the parser: it may repeat a password.
    let file: Auths = serde_json::from_slice(data).map_err(|e| bad(Some(e.line())))?;
    let mut logins = BTreeMap::new();
    for (name, auth) in file.auths {
        // Docker writes "https://index.docker.io/v1/" for its own registry.
        let host = name.split_once("://").map_or(&name[..], |(_, rest)| rest);
        let (host, part) = host.split_once('/').unwrap_or((host, ""));
        let host = host.parse().map_err(|_| bad(None))?;
        let part = match part.trim_end_matches('/') {
            // Tokens for the website of Docker Hub. A login there with a browser leaves them next to the real entry.
            "v1/access-token" | "v1/refresh-token" => continue,
            // The API, not a repository.
            "v1" | "v2" => "",
            part => part,
        };
        let (username, password) = match (auth.auth, auth.username, auth.password) {
            (Some(auth), ..) => {
                let pair = BASE64_STANDARD.decode(auth).map_err(|_| bad(None))?;
                let pair = String::from_utf8(pair).map_err(|_| bad(None))?;
                let (username, password) = pair.split_once(':').ok_or_else(|| bad(None))?;
                (username.to_owned(), password.to_owned())
            }
            (None, Some(username), Some(password)) => (username, password),
            // Docker leaves an entry like this when a helper program has the password.
            _ => continue,
        };
        if username.contains(':') {
            return Err(bad(None));
        }
        logins.insert((host, part.to_owned()), Login { username, password });
    }
    Ok(Logins(logins))
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum NoProxy {
    Everything,
    Host { name: String, port: Option<u16> },
    Network { address: IpAddr, bits: u8 },
}

impl NoProxy {
    pub fn parse(text: &str) -> Option<Self> {
        let text = text.trim();
        if text == "*" {
            return Some(NoProxy::Everything);
        }
        if let Some((address, bits)) = text.split_once('/') {
            let address: IpAddr = address.parse().ok()?;
            let bits = bits.parse().ok()?;
            let most = if address.is_ipv4() { 32 } else { 128 };
            return (bits <= most).then_some(NoProxy::Network { address, bits });
        }
        if let Ok(address) = text.parse::<IpAddr>() {
            let bits = if address.is_ipv4() { 32 } else { 128 };
            return Some(NoProxy::Network { address, bits });
        }
        let text = text.strip_prefix('*').unwrap_or(text);
        let host = text.strip_prefix('.').unwrap_or(text).to_ascii_lowercase();
        // Not `Host`, which takes the names of Docker Hub for one.
        let _: Host = host.parse().ok()?;
        let authority: ureq::http::uri::Authority = host.parse().ok()?;
        Some(NoProxy::Host {
            name: authority.host().to_owned(),
            port: authority.port_u16(),
        })
    }

    /// `host` as in a URL, so an IPv6 address is in brackets.
    pub fn matches(&self, host: &str, port: u16) -> bool {
        let host = host.to_ascii_lowercase();
        match self {
            NoProxy::Everything => true,
            NoProxy::Host { name, port: only } => {
                only.is_none_or(|only| only == port)
                    && host
                        .strip_suffix(&name[..])
                        .is_some_and(|rest| rest.is_empty() || rest.ends_with('.'))
            }
            NoProxy::Network { address, bits } => {
                let host = host.trim_start_matches('[').trim_end_matches(']');
                match (address, host.parse()) {
                    (IpAddr::V4(network), Ok(IpAddr::V4(host))) => {
                        let differ = network.to_bits() ^ host.to_bits();
                        differ.checked_shr(32 - u32::from(*bits)).unwrap_or(0) == 0
                    }
                    (IpAddr::V6(network), Ok(IpAddr::V6(host))) => {
                        let differ = network.to_bits() ^ host.to_bits();
                        differ.checked_shr(128 - u32::from(*bits)).unwrap_or(0) == 0
                    }
                    _ => false,
                }
            }
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::fs::{self, Permissions};
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn a_short_configuration_is_enough() {
        let text = r#"{"sources": [{"repository": "ghcr.io/netdata/agent"}]}"#;
        let config: Config = serde_json::from_str(text).unwrap();
        assert!(config.system_ca && !config.sources[0].plain_http);
        let settings = Settings::load(&config).unwrap().0;
        assert_eq!(settings.stall_timeout, Duration::from_secs(30));
        for bad in [
            r#"{"source": []}"#,
            r#"{"sources": [{"repository": "ghcr.io/a", "http": true}]}"#,
            r#"{"proxy": "http://user:secret@proxy"}"#,
        ] {
            let error = serde_json::from_str::<Config>(bad).unwrap_err();
            assert!(!error.to_string().contains("secret"), "{error}");
        }
        assert!(matches!(
            Settings::load(&Config::default()),
            Err(ConfigError::NoSource)
        ));
        for bad in [0, u64::MAX] {
            let config = Config {
                total_timeout: bad,
                ..config.clone()
            };
            assert!(matches!(Settings::load(&config), Err(ConfigError::Timeout)));
        }
    }

    fn with_credentials(text: &str, mode: u32) -> Result<Settings, ConfigError> {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("auth.json");
        fs::write(&path, text).unwrap();
        fs::set_permissions(&path, Permissions::from_mode(mode)).unwrap();
        let source = |name: &str| Source {
            repository: name.parse().unwrap(),
            plain_http: false,
            token_service: None,
        };
        Settings::load(&Config {
            sources: vec![source("docker.io/a"), source("reg:5000/a"), source("reg/a")],
            credentials_file: Some(path),
            proxy: Some("http://proxy:3128".parse().unwrap()),
            ..Default::default()
        })
    }

    #[test]
    fn credentials_go_to_their_registry() {
        // "dTpzZWM6cmV0" is "u:sec:ret".
        let settings = with_credentials(
            r#"{"auths": {
                "https://index.docker.io/v1/": {"auth": "dTpzZWM6cmV0"},
                "reg:5000": {"username": "v", "password": "w"},
                "proxy:3128": {"username": "p", "password": "q"},
                "helper": {}
            }, "credsStore": "x"}"#,
            0o600,
        )
        .unwrap();
        let login = |username: &str, password: &str| {
            Some(Login {
                username: username.into(),
                password: password.into(),
            })
        };
        let found: Vec<_> = settings.0.sources.iter().map(|s| s.login.clone()).collect();
        assert_eq!(found, [login("u", "sec:ret"), login("v", "w"), None]);
        assert_eq!(settings.0.proxy.as_ref().unwrap().1, login("p", "q"));
        let shown = format!("{settings:?}");
        assert!(!shown.contains("ret") && !shown.contains("dTpz"), "{shown}");
    }

    #[test]
    fn the_entry_that_says_most_wins() {
        let entry = |name: &str| format!(r#""{name}": {{"username": "u", "password": "{name}"}}"#);
        let names = [
            "https://index.docker.io/v1/",
            "https://index.docker.io/v1/access-token",
            "https://index.docker.io/v1/refresh-token",
            "reg/a",
            "reg/a/b/",
            "reg/a/b/c/d",
            "reg/v2/",
            "other/a",
        ];
        let text = format!(r#"{{"auths": {{{}}}}}"#, names.map(entry).join(","));
        let logins = logins(Path::new("x"), text.as_bytes()).unwrap();
        for (repository, name) in [
            ("docker.io/a/b", Some(names[0])),
            ("reg/a", Some("reg/a")),
            ("reg/a/x", Some("reg/a")),
            ("reg/a/b/c", Some("reg/a/b/")),
            ("reg/a/b/c/d", Some("reg/a/b/c/d")),
            // The whole registry, not a name that begins alike.
            ("reg/ab", Some("reg/v2/")),
            ("other/b", None),
        ] {
            let found = logins.of(&repository.parse().unwrap());
            let found = found.map(|login| login.password);
            assert_eq!(found.as_deref(), name, "{repository}");
        }
        assert!(logins.of_host(&"other".parse().unwrap()).is_none());
    }

    #[test]
    fn bad_credentials_are_refused_and_not_repeated() {
        assert!(matches!(
            with_credentials(r#"{"auths": {}}"#, 0o640),
            Err(ConfigError::NotPrivate(_))
        ));
        for text in [
            r#""secret""#,
            r#"{"auths": "secret"}"#,
            r#"{"auths": {"reg": "secret"}}"#,
            r#"{"auths": {"reg": {"auth": "secret!"}}}"#,
            r#"{"auths": {"reg": {"auth": "c2VjcmV0"}}}"#,
            r#"{"auths": {"reg": {"username": "a:b", "password": "secret"}}}"#,
            r#"{"auths": {"u:secret@reg": {"username": "a", "password": "b"}}}"#,
        ] {
            let error = with_credentials(text, 0o600).unwrap_err();
            assert!(matches!(error, ConfigError::Credentials { .. }), "{text}");
            let shown = format!("{error} {error:?}");
            assert!(
                !shown.contains("secret") && !shown.contains("c2Vj"),
                "{shown}"
            );
        }
    }

    #[test]
    fn special_files_are_not_read() {
        let config = |path: &str| Config {
            sources: vec![Source {
                repository: "reg/a".parse().unwrap(),
                plain_http: false,
                token_service: None,
            }],
            ca_file: Some(path.into()),
            ..Default::default()
        };
        for path in ["/dev/zero", "/", "/nonexistent"] {
            let result = Settings::load(&config(path));
            assert!(matches!(result, Err(ConfigError::Read { .. })), "{path}");
        }
    }

    #[test]
    fn no_proxy() {
        for (entry, host, port, expected) in [
            ("*", "a", 1, true),
            ("example.com", "example.com", 443, true),
            ("example.com", "a.Example.com", 443, true),
            (".example.com", "a.example.com", 443, true),
            ("*.example.com", "a.example.com", 443, true),
            ("example.com", "badexample.com", 443, false),
            ("example.com", "example.com.org", 443, false),
            ("example.com:5000", "example.com", 5000, true),
            ("example.com:5000", "example.com", 443, false),
            ("docker.io", "registry-1.docker.io", 443, true),
            ("registry-1.docker.io", "registry-1.docker.io", 443, true),
            ("10.0.0.0/8", "10.1.2.3", 1, true),
            ("10.0.0.0/8", "11.1.2.3", 1, false),
            ("0.0.0.0/0", "11.1.2.3", 1, true),
            ("0.0.0.0/0", "[::1]", 1, false),
            ("10.1.2.3", "10.1.2.3", 1, true),
            ("10.1.2.3", "10.1.2.4", 1, false),
            ("fd00::/8", "[fd12::1]", 1, true),
            ("fd00::/8", "[fe12::1]", 1, false),
            ("::1", "[::1]", 1, true),
            ("::/0", "[::1]", 1, true),
            ("10.0.0.0/8", "10.example.com", 1, false),
        ] {
            let parsed = NoProxy::parse(entry).unwrap();
            assert_eq!(
                parsed.matches(host, port),
                expected,
                "{entry} {host}:{port}"
            );
        }
        for bad in ["", ".", "10.0.0.0/33", "a/8", "a b", "u@h"] {
            assert_eq!(NoProxy::parse(bad), None, "{bad}");
        }
    }
}
