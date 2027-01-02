// SPDX-License-Identifier: GPL-3.0-or-later
//! Service names as ports, which C resolves with `getaddrinfo()`.

use crate::system;

/// The port of `name` in the text of a services database: `name port/protocol [alias...] [# comment]`.
pub(super) fn port_in(services: &str, name: &str, udp: bool) -> Option<u16> {
    let protocol = if udp { "udp" } else { "tcp" };
    services.lines().find_map(|line| {
        let mut words = line.split('#').next()?.split_ascii_whitespace();
        let official = words.next()?;
        let (port, of) = words.next()?.split_once('/')?;
        if of != protocol || !(official == name || words.any(|alias| alias == name)) {
            return None;
        }
        port.parse().ok()
    })
}

/// The port of `name` on this system.
pub(super) fn port(name: &str, udp: bool) -> Option<u16> {
    port_in(
        &std::fs::read_to_string(system::services_file()).ok()?,
        name,
        udp,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_port_is_found_by_name_alias_and_protocol() {
        let text = "# comment\ngraphite 2003/tcp carbon # line receiver\nstatsd 8125/udp\n";
        assert_eq!(port_in(text, "graphite", false), Some(2003));
        assert_eq!(port_in(text, "carbon", false), Some(2003));
        assert_eq!(port_in(text, "statsd", true), Some(8125));
        assert_eq!(port_in(text, "statsd", false), None);
        assert_eq!(port_in(text, "line", false), None);
    }
}
