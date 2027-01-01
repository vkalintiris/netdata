// SPDX-License-Identifier: GPL-3.0-or-later

use std::collections::HashMap;

use super::*;

#[derive(Default)]
struct Fake {
    variables: HashMap<&'static str, &'static str>,
    files: HashMap<&'static str, &'static str>,
    readable: Vec<&'static str>,
}

impl System for Fake {
    fn variable(&self, name: &str) -> Option<String> {
        self.variables.get(name).map(|v| v.to_string())
    }

    fn read(&self, path: &Path) -> Option<String> {
        self.files.get(path.to_str()?).map(|v| v.to_string())
    }

    fn is_readable(&self, path: &Path) -> bool {
        path.to_str().is_some_and(|p| self.readable.contains(&p))
    }

    fn home_of_user(&self) -> Option<PathBuf> {
        Some(PathBuf::from("/var/lib/netdata"))
    }

    fn login_name(&self, preferred: Option<&str>) -> Option<String> {
        Some(preferred.unwrap_or("netdata").to_string())
    }
}

fn host(name: &str, port: u16) -> Address {
    Address::Host {
        name: name.to_string(),
        port,
    }
}

#[test]
fn without_configuration_the_socket_then_localhost() {
    let mut system = Fake::default();
    let server = Server::discover(&system);
    assert_eq!(server.address, host("localhost", 631));
    assert_eq!(server.encryption, Encryption::IfRequested);
    assert_eq!(server.version, (2, 0));
    assert_eq!(server.user, "netdata");

    let (socket, state_dir) = if cfg!(target_os = "macos") {
        ("/private/var/run/cupsd", "/private/etc/cups")
    } else {
        ("/run/cups/cups.sock", "/run/cups")
    };
    system.readable = vec!["/run/cups", socket];
    let server = Server::discover(&system);
    assert_eq!(server.address, Address::Socket(socket.into()));
    assert_eq!(server.state_dir, PathBuf::from(state_dir));
}

#[test]
#[cfg(target_os = "macos")]
fn the_files_do_not_name_the_server_on_macos() {
    let mut system = Fake::default();
    system.files.insert(
        "/var/lib/netdata/.cups/client.conf",
        "ServerName elsewhere\nUser someone\n",
    );
    let server = Server::discover(&system);
    assert_eq!(server.address, host("localhost", 631));
    assert_eq!(server.user, "someone");
}

#[test]
#[cfg(not(target_os = "macos"))]
fn the_user_file_overrides_the_system_file_and_the_environment_both() {
    let mut system = Fake::default();
    let system_file = format!("{CONFIG_DIR}/client.conf").leak();
    system.files.insert(
        system_file,
        "# comment\nServerName first:1\nUser  from\\#system # trailing\nEncryption Required\n",
    );
    let server = Server::discover(&system);
    assert_eq!(server.address, host("first", 1));
    assert_eq!(server.user, "from#system");
    assert_eq!(server.encryption, Encryption::Required);

    system.files.insert(
        "/var/lib/netdata/.cups/client.conf",
        "servername second/version=1.1\n",
    );
    system.variables.insert("IPP_PORT", "8631");
    let server = Server::discover(&system);
    assert_eq!(server.address, host("second", 8631));
    assert_eq!(server.version, (1, 1));

    system.variables.insert("CUPS_SERVER", "[::1]:443");
    system.variables.insert("CUPS_ENCRYPTION", "never");
    let server = Server::discover(&system);
    assert_eq!(server.address, host("::1", 443));
    assert_eq!(server.encryption, Encryption::Always);
}

#[test]
fn server_names() {
    let parse = |text| parse_server_name(text, 631).0;
    assert_eq!(parse("fe80::2"), host("fe80::2", 631));
    assert_eq!(parse("[fe80::2]"), host("fe80::2", 631));
    assert_eq!(parse("print.example:80"), host("print.example", 80));
    assert_eq!(parse("/tmp/x.sock"), Address::Socket("/tmp/x.sock".into()));
}
