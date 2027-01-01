// SPDX-License-Identifier: GPL-3.0-or-later

//! Which CUPS server to ask, as CUPS clients decide it: `client.conf` of the system, then
//! `~/.cups/client.conf`, then the environment; without a server name the local domain socket,
//! and without that `localhost`. On macOS the files cannot name the server.

use std::path::{Path, PathBuf};

use nd_plugin::Environment;

const DEFAULT_PORT: u16 = 631;
/// Where `client.conf` is.
#[cfg(target_os = "linux")]
const CONFIG_DIR: &str = "/etc/cups";
/// The port installs there.
#[cfg(target_os = "freebsd")]
const CONFIG_DIR: &str = "/usr/local/etc/cups";
#[cfg(target_os = "macos")]
const CONFIG_DIR: &str = "/private/etc/cups";
#[cfg(not(target_os = "macos"))]
const SOCKETS: [&str; 2] = ["/run/cups/cups.sock", "/var/run/cups/cups.sock"];
#[cfg(target_os = "macos")]
const SOCKETS: [&str; 1] = ["/private/var/run/cupsd"];

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Address {
    Socket(PathBuf),
    Host { name: String, port: u16 },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Encryption {
    Never,
    /// TLS only when the server asks for it.
    IfRequested,
    /// TLS by HTTP upgrade before the first request.
    Required,
    /// TLS from the first byte.
    Always,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Server {
    pub address: Address,
    /// IPP version of the requests.
    pub version: (u8, u8),
    pub encryption: Encryption,
    /// User name that requests and local authentication carry.
    pub user: String,
    /// Where `cupsd` puts the certificates of local authentication.
    pub state_dir: PathBuf,
}

/// What the choice of the server reads from the system.
pub trait System {
    fn variable(&self, name: &str) -> Option<String>;
    fn read(&self, path: &Path) -> Option<String>;
    fn is_readable(&self, path: &Path) -> bool;
    fn home_of_user(&self) -> Option<PathBuf>;
    /// The login name of the process. `preferred` wins if it is a name of the same user id.
    fn login_name(&self, preferred: Option<&str>) -> Option<String>;
}

#[derive(Default)]
struct Settings {
    server_name: Option<String>,
    user: Option<String>,
    encryption: Option<Encryption>,
}

impl Settings {
    fn read_file(&mut self, text: &str) {
        for line in text.lines() {
            let Some((key, value)) = directive(line) else {
                continue;
            };
            match key.to_ascii_lowercase().as_str() {
                // as libcups there: a Mac asks its own server whatever the file says
                "servername" if !cfg!(target_os = "macos") => self.server_name = Some(value),
                "user" => self.user = Some(value),
                "encryption" => self.encryption = Some(encryption(&value)),
                _ => {}
            }
        }
    }

    fn read_environment(&mut self, system: &impl System) {
        let set = |name| system.variable(name).filter(|v| !v.is_empty());
        if let Some(v) = set("CUPS_SERVER") {
            self.server_name = Some(v);
        }
        if let Some(v) = set("CUPS_USER") {
            self.user = Some(v);
        }
        if let Some(v) = set("CUPS_ENCRYPTION") {
            self.encryption = Some(encryption(&v));
        }
    }
}

/// `Key value` of a configuration line; `#` starts a comment unless written `\#`.
fn directive(line: &str) -> Option<(String, String)> {
    let mut text = String::new();
    for c in line.chars() {
        if c == '#' {
            if text.ends_with('\\') {
                text.pop();
            } else {
                break;
            }
        }
        text.push(c);
    }
    let (key, value) = text.trim().split_once(char::is_whitespace)?;
    Some((key.to_string(), value.trim().to_string()))
}

fn encryption(value: &str) -> Encryption {
    match value.to_ascii_lowercase().as_str() {
        "never" => Encryption::Never,
        "always" => Encryption::Always,
        "required" => Encryption::Required,
        _ => Encryption::IfRequested,
    }
}

/// Splits `host[:port][/version=M.m]`.
fn parse_server_name(text: &str, default_port: u16) -> (Address, (u8, u8)) {
    let mut version = (2, 0);
    if text.starts_with('/') {
        return (Address::Socket(PathBuf::from(text)), version);
    }
    let mut host = text;
    if let Some((before, option)) = host.rsplit_once('/') {
        host = before;
        version = match option {
            "version=1.0" => (1, 0),
            "version=1.1" => (1, 1),
            "version=2.1" => (2, 1),
            "version=2.2" => (2, 2),
            _ => version,
        };
    }
    let mut port = default_port;
    if let Some((before, digits)) = host.rsplit_once(':')
        && let Ok(number) = digits.parse()
        // a bare IPv6 address has colons too: then there is no port
        && (!before.contains(':') || before.ends_with(']'))
    {
        host = before;
        port = number;
    }
    let name = host
        .trim_start_matches('[')
        .trim_end_matches(']')
        .to_string();
    (Address::Host { name, port }, version)
}

impl Server {
    pub fn discover(system: &impl System) -> Self {
        let mut settings = Settings::default();
        let root = system
            .variable("CUPS_SERVERROOT")
            .map_or_else(|| PathBuf::from(CONFIG_DIR), PathBuf::from);
        if let Some(text) = system.read(&root.join("client.conf")) {
            settings.read_file(&text);
        }
        let home = system
            .variable("HOME")
            .map(PathBuf::from)
            .or_else(|| system.home_of_user());
        if let Some(text) = home.and_then(|h| system.read(&h.join(".cups/client.conf"))) {
            settings.read_file(&text);
        }
        settings.read_environment(system);

        let server_name = settings.server_name.unwrap_or_else(|| {
            SOCKETS
                .iter()
                .find(|socket| system.is_readable(Path::new(socket)))
                .map_or("localhost", |socket| socket)
                .to_string()
        });
        let default_port = system
            .variable("IPP_PORT")
            .and_then(|v| v.parse().ok())
            .filter(|&port| port > 0)
            .unwrap_or(DEFAULT_PORT);
        let (address, version) = parse_server_name(&server_name, default_port);

        let mut encryption = settings.encryption.unwrap_or(Encryption::IfRequested);
        if matches!(address, Address::Host { port: 443, .. }) {
            encryption = Encryption::Always;
        }
        let user = settings
            .user
            .or_else(|| system.login_name(system.variable("USER").as_deref()))
            .unwrap_or_else(|| "unknown".to_string());
        let state_dir = system
            .variable("CUPS_STATEDIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| default_state_dir(system));

        Self {
            address,
            version,
            encryption,
            user,
            state_dir,
        }
    }
}

/// The directory of the socket.
#[cfg(not(target_os = "macos"))]
fn default_state_dir(system: &impl System) -> PathBuf {
    SOCKETS
        .iter()
        .filter_map(|socket| Path::new(socket).parent())
        .find(|parent| system.is_readable(parent))
        .map_or_else(|| PathBuf::from("/run/cups"), Path::to_path_buf)
}

/// `StateDir` of `cups-files.conf` there; the socket is elsewhere.
#[cfg(target_os = "macos")]
fn default_state_dir(_: &impl System) -> PathBuf {
    PathBuf::from("/private/etc/cups")
}

/// The real system.
#[derive(Clone)]
pub struct Host {
    /// The process itself has no variables any more.
    environment: Environment,
}

impl Host {
    pub fn new(environment: Environment) -> Self {
        Self { environment }
    }
}

impl System for Host {
    fn variable(&self, name: &str) -> Option<String> {
        self.environment.get(name).map(str::to_owned)
    }

    fn read(&self, path: &Path) -> Option<String> {
        std::fs::read(path)
            .ok()
            .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
    }

    fn is_readable(&self, path: &Path) -> bool {
        nix::unistd::access(path, nix::unistd::AccessFlags::R_OK).is_ok()
    }

    fn home_of_user(&self) -> Option<PathBuf> {
        user_by_id().map(|user| user.dir)
    }

    fn login_name(&self, preferred: Option<&str>) -> Option<String> {
        let own = nix::unistd::getuid();
        preferred
            .and_then(|name| nix::unistd::User::from_name(name).ok().flatten())
            .filter(|user| user.uid == own)
            .or_else(user_by_id)
            .map(|user| user.name)
    }
}

fn user_by_id() -> Option<nix::unistd::User> {
    nix::unistd::User::from_uid(nix::unistd::getuid())
        .ok()
        .flatten()
}

#[cfg(test)]
#[path = "server_tests.rs"]
mod tests;
