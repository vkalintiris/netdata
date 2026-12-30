//! The `bind to` syntax and the listening sockets, as `listen-sockets.c` sets them up.

use std::net::{SocketAddr, TcpListener, ToSocketAddrs, UdpSocket};
use std::os::fd::OwnedFd;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixListener;
use std::path::Path;

use socket2::{Domain, Protocol, SockAddr, Socket, Type};

use crate::acl::Acl;

const MAX_LISTENERS: usize = 50;
const RECEIVE_BUFFER: usize = 32 * 1024 * 1024;
pub(crate) const DEFAULT_PORT: u16 = 19999;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BindKind {
    Tcp,
    Udp,
    Unix,
}

/// One entry of `bind to`:
/// `[tcp:|udp:]host[%interface][:port][=acl|acl^SSL=optional|force]` or `unix:/path`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Binding {
    pub kind: BindKind,
    /// `None` binds every address. The path for a unix socket.
    pub host: Option<String>,
    pub interface: Option<String>,
    /// A number or a service name.
    pub port: String,
    pub(crate) acl: Acl,
}

const EVERYTHING: Acl = Acl(Acl::DASHBOARD.0
    | Acl::REGISTRY.0
    | Acl::BADGES.0
    | Acl::MANAGEMENT.0
    | Acl::NETDATACONF.0
    | Acl::STREAMING.0
    | Acl::MCP.0
    | Acl::SSL_DEFAULT.0);

fn acl_word(word: &str) -> Acl {
    let (name, ssl) = word.split_once('^').unwrap_or((word, ""));
    let mut acl = match ssl {
        "SSL=optional" => Acl::SSL_OPTIONAL,
        "SSL=force" => Acl::SSL_FORCE,
        _ => Acl::NONE,
    };
    acl |= match name {
        "dashboard" => Acl::DASHBOARD,
        "registry" => Acl::REGISTRY,
        "badges" => Acl::BADGES,
        "management" => Acl::MANAGEMENT,
        "streaming" => Acl::STREAMING,
        "netdata.conf" => Acl::NETDATACONF,
        "mcp" => Acl::MCP,
        _ => Acl::NONE,
    };
    acl
}

impl Binding {
    pub fn parse(entry: &str, default_port: u16) -> Binding {
        if let Some(path) = entry.strip_prefix("unix:") {
            return Binding {
                kind: BindKind::Unix,
                host: Some(path.to_string()),
                interface: None,
                port: String::new(),
                acl: EVERYTHING | Acl::API_UNIX,
            };
        }
        let (kind, mut acl, rest) = if let Some(rest) = entry.strip_prefix("tcp:") {
            (BindKind::Tcp, Acl::API, rest)
        } else if let Some(rest) = entry.strip_prefix("udp:") {
            (BindKind::Udp, Acl::API_UDP, rest)
        } else {
            (BindKind::Tcp, Acl::NONE, entry)
        };

        let (host, mut rest) = if let Some(v6) = rest.strip_prefix('[') {
            v6.split_once(']').unwrap_or((v6, ""))
        } else {
            rest.split_at(rest.find([':', '%', '=']).unwrap_or(rest.len()))
        };
        let mut interface = None;
        if let Some(after) = rest.strip_prefix('%') {
            let (name, tail) = after.split_at(after.find([':', '=']).unwrap_or(after.len()));
            interface = (!name.is_empty()).then(|| name.to_string());
            rest = tail;
        }
        let mut port = "";
        if let Some(after) = rest.strip_prefix(':') {
            (port, rest) = after.split_at(after.find('=').unwrap_or(after.len()));
        }
        match rest.split_once('=') {
            Some((_, words)) => {
                for word in words.split('|') {
                    acl |= acl_word(word);
                }
            }
            None => acl |= EVERYTHING,
        }
        if !acl.intersects(Acl::SSL_OPTIONAL | Acl::SSL_FORCE) {
            acl |= Acl::SSL_DEFAULT;
        }

        Binding {
            kind,
            host: (!matches!(host, "" | "any" | "all") && !host.starts_with('*'))
                .then(|| host.to_string()),
            interface,
            port: if port.is_empty() {
                default_port.to_string()
            } else {
                port.to_string()
            },
            acl,
        }
    }

    /// The entries of a `bind to` value, separated by spaces or commas.
    pub fn parse_list(value: &str, default_port: u16) -> Vec<Binding> {
        value
            .split(|c: char| c.is_ascii_whitespace() || c == ',')
            .filter(|e| !e.is_empty())
            .map(|e| Binding::parse(e, default_port))
            .collect()
    }
}

pub(crate) enum ListenSocket {
    Tcp(TcpListener),
    Unix(UnixListener),
    /// Bound like C does; nothing speaks HTTP over it.
    Udp(#[allow(dead_code)] UdpSocket),
}

/// An open socket and what it offers.
pub struct Listener {
    /// `tcp:127.0.0.1:19999`, `tcp:[::]:19999` or `unix:/path`.
    pub(crate) name: String,
    pub(crate) acl: Acl,
    /// The bound address; `None` for a unix socket.
    pub address: Option<SocketAddr>,
    pub(crate) socket: ListenSocket,
}

fn open_unix(path: &str, backlog: i32, user: Option<u32>) -> std::io::Result<UnixListener> {
    let socket = Socket::new(Domain::UNIX, Type::STREAM, None)?;
    socket.set_nonblocking(true)?;
    let _ = socket.set_recv_buffer_size(RECEIVE_BUFFER);
    let place = nd_files::make_place_for_socket(Path::new(path), user)?;
    // the file gets the mode of the socket, less the umask: its path is not used again, which others may have replaced
    std::fs::File::from(OwnedFd::from(socket.try_clone()?))
        .set_permissions(std::fs::Permissions::from_mode(0o666))?;
    socket.bind(&SockAddr::unix(place.path())?)?;
    socket.listen(backlog)?;
    Ok(socket.into())
}

fn open_inet(address: SocketAddr, kind: BindKind, backlog: i32) -> std::io::Result<ListenSocket> {
    let (ty, protocol) = match kind {
        BindKind::Udp => (Type::DGRAM, Protocol::UDP),
        _ => (Type::STREAM, Protocol::TCP),
    };
    let socket = Socket::new(Domain::for_address(address), ty, Some(protocol))?;
    socket.set_reuse_address(true)?;
    socket.set_nonblocking(true)?;
    let _ = socket.set_recv_buffer_size(RECEIVE_BUFFER);
    if address.is_ipv6() {
        socket.set_only_v6(true)?;
    }
    socket.bind(&address.into())?;
    if kind == BindKind::Udp {
        return Ok(ListenSocket::Udp(socket.into()));
    }
    socket.listen(backlog)?;

    Ok(ListenSocket::Tcp(socket.into()))
}

fn resolve(binding: &Binding) -> std::io::Result<Vec<SocketAddr>> {
    let port: u16 = binding
        .port
        .parse()
        .ok()
        .or_else(|| crate::sys::service_port(&binding.port, binding.kind == BindKind::Udp))
        .ok_or_else(|| std::io::Error::other(format!("unknown port '{}'", binding.port)))?;
    match &binding.host {
        None => Ok(vec![
            SocketAddr::from(([0u8; 4], port)),
            SocketAddr::from(([0u16; 8], port)),
        ]),
        Some(host) => Ok((host.as_str(), port).to_socket_addrs()?.collect()),
    }
}

fn name(kind: BindKind, address: SocketAddr) -> String {
    let protocol = if kind == BindKind::Udp { "udp" } else { "tcp" };
    format!("{protocol}:{address}")
}

/// Opens every address of every entry. An entry that fails is logged and skipped.
pub(crate) fn open(
    bind_to: &str,
    default_port: u16,
    backlog: i32,
    user: Option<u32>,
) -> Vec<Listener> {
    let mut listeners = Vec::new();
    for binding in Binding::parse_list(bind_to, default_port) {
        if binding.kind == BindKind::Unix {
            let path = binding.host.as_deref().unwrap_or_default();
            match open_unix(path, backlog, user) {
                Ok(socket) => listeners.push(Listener {
                    name: format!("unix:{path}"),
                    acl: binding.acl,
                    address: None,
                    socket: ListenSocket::Unix(socket),
                }),
                Err(e) => tracing::error!("cannot create unix socket '{path}': {e}"),
            }
            continue;
        }
        let addresses = match resolve(&binding) {
            Ok(addresses) => addresses,
            Err(e) => {
                let host = binding.host.as_deref().unwrap_or("*");
                tracing::error!("cannot resolve '{host}', port '{}': {e}", binding.port);
                continue;
            }
        };
        let scope = binding.interface.as_deref().map(|i| {
            let index = crate::sys::interface_index(i);
            if index == 0 {
                tracing::error!("no network interface named '{i}'");
            }
            index
        });
        for mut address in addresses {
            if let (SocketAddr::V6(v6), Some(scope)) = (&mut address, scope) {
                v6.set_scope_id(scope);
            }
            match open_inet(address, binding.kind, backlog) {
                Ok(socket) => {
                    let bound = match &socket {
                        ListenSocket::Tcp(s) => s.local_addr().ok(),
                        ListenSocket::Udp(s) => s.local_addr().ok(),
                        ListenSocket::Unix(_) => None,
                    };
                    listeners.push(Listener {
                        name: name(binding.kind, bound.unwrap_or(address)),
                        acl: binding.acl,
                        address: bound,
                        socket,
                    });
                }
                Err(e) => tracing::error!("cannot listen on {address}: {e}"),
            }
        }
    }
    if listeners.len() > MAX_LISTENERS {
        tracing::error!("too many listening sockets, keeping {MAX_LISTENERS}");
        listeners.truncate(MAX_LISTENERS);
    }
    listeners
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The reading of `bind_to_this()` in `listen-sockets.c`.
    #[test]
    fn bind_to_entries() {
        let everything = EVERYTHING | Acl::SSL_DEFAULT;
        let some = Acl::DASHBOARD | Acl::MCP | Acl::SSL_DEFAULT;
        type Case<'a> = (
            &'a str,
            BindKind,
            Option<&'a str>,
            Option<&'a str>,
            &'a str,
            Acl,
        );
        let cases: [Case; 9] = [
            ("*", BindKind::Tcp, None, None, "19999", everything),
            ("all:80", BindKind::Tcp, None, None, "80", everything),
            (
                "tcp:localhost:http",
                BindKind::Tcp,
                Some("localhost"),
                None,
                "http",
                Acl::API | everything,
            ),
            (
                "udp:10.0.0.1",
                BindKind::Udp,
                Some("10.0.0.1"),
                None,
                "19999",
                Acl::API_UDP | everything,
            ),
            (
                "[fe80::1]%eth0:1234",
                BindKind::Tcp,
                Some("fe80::1"),
                Some("eth0"),
                "1234",
                everything,
            ),
            (
                "h%lo=dashboard|mcp|bogus",
                BindKind::Tcp,
                Some("h"),
                Some("lo"),
                "19999",
                some,
            ),
            (
                "h:1=streaming^SSL=force",
                BindKind::Tcp,
                Some("h"),
                None,
                "1",
                Acl::STREAMING | Acl::SSL_FORCE,
            ),
            (
                "h=registry|badges^SSL=optional",
                BindKind::Tcp,
                Some("h"),
                None,
                "19999",
                Acl::REGISTRY | Acl::BADGES | Acl::SSL_OPTIONAL,
            ),
            (
                "h=",
                BindKind::Tcp,
                Some("h"),
                None,
                "19999",
                Acl::SSL_DEFAULT,
            ),
        ];
        for (entry, kind, host, interface, port, acl) in cases {
            let expected = Binding {
                kind,
                host: host.map(String::from),
                interface: interface.map(String::from),
                port: port.into(),
                acl,
            };
            assert_eq!(Binding::parse(entry, 19999), expected, "{entry}");
        }
        assert_eq!(Binding::parse_list(" a, b\t,c ", 1).len(), 3);
    }

    #[test]
    fn a_unix_socket_has_its_mode_from_the_start() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sock");
        // what the umask leaves of all bits
        std::fs::write(dir.path().join("file"), "").unwrap();
        let mode = |name: &str| {
            let of = std::fs::symlink_metadata(dir.path().join(name)).unwrap();
            of.permissions().mode() & 0o777
        };
        // the second time there is an old socket
        for _ in 0..2 {
            open_unix(path.to_str().unwrap(), 5, None).unwrap();
            assert_eq!(mode("sock"), mode("file"));
        }
        // nothing but a socket is replaced
        std::fs::remove_file(&path).unwrap();
        std::os::unix::fs::symlink(dir.path().join("file"), &path).unwrap();
        for name in ["sock", "file"] {
            let path = dir.path().join(name);
            assert!(open_unix(path.to_str().unwrap(), 5, None).is_err());
            assert!(path.metadata().unwrap().is_file());
        }
    }

    #[test]
    fn service_names_and_interfaces() {
        // loopback with a service name, and with its interface
        for entry in ["127.0.0.1:http", "[::1]%lo:0"] {
            let addresses = resolve(&Binding::parse(entry, 19999)).unwrap();
            let port = if entry.ends_with("http") { 80 } else { 0 };
            assert_eq!(addresses[0].port(), port, "{entry}");
        }
        assert!(resolve(&Binding::parse("127.0.0.1:no-such-service", 1)).is_err());
    }
}
