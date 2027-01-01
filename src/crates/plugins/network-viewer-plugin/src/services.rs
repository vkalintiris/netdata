// SPDX-License-Identifier: GPL-3.0-or-later
//! Names for the numbers of ports.

use std::{collections::HashMap, fs};

use crate::system;

/// The names of ports that services have.
pub struct Services {
    /// By port and protocol, as `tcp`.
    names: HashMap<(u16, String), String>,
}

impl Services {
    pub fn new() -> Self {
        let file = fs::read(system::services_file()).unwrap_or_default();
        Self::parse(&String::from_utf8_lossy(&file))
    }

    /// Lines as `https 443/tcp # comment`. The first name of a port counts, but Netdata knows its own ports itself.
    pub fn parse(text: &str) -> Self {
        let mut names = HashMap::from([
            ((19999, "tcp".to_owned()), "netdata".to_owned()),
            ((8125, "tcp".to_owned()), "statsd".to_owned()),
            ((8125, "udp".to_owned()), "statsd".to_owned()),
        ]);
        for line in text.lines() {
            let mut words = line.split('#').next().unwrap_or("").split_whitespace();
            if let (Some(name), Some(place)) = (words.next(), words.next())
                && let Some((port, protocol)) = place.split_once('/')
                && let Ok(port) = port.parse()
            {
                let place = (port, protocol.to_owned());
                names.entry(place).or_insert_with(|| name.to_owned());
            }
        }
        Self { names }
    }

    /// The name of the service, or the port with its protocol, as `4433/tcp`.
    pub fn name(&self, port: u16, protocol: &str) -> String {
        let known = self.names.get(&(port, protocol.to_owned()));
        known
            .cloned()
            .unwrap_or_else(|| format!("{port}/{protocol}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn services_have_the_first_name_of_their_port() {
        let services = Services::parse(
            "# comment\nhttps 443/tcp # web\nother 443/tcp\nhttps\t443/udp h3\nmine 19999/tcp\nbad x/tcp\nshort\n",
        );
        for (port, protocol, name) in [
            (443, "tcp", "https"),
            (443, "udp", "https"),
            (19999, "tcp", "netdata"),
            (19999, "udp", "19999/udp"),
            (8125, "udp", "statsd"),
            (4433, "tcp", "4433/tcp"),
        ] {
            assert_eq!(services.name(port, protocol), name);
        }
    }
}
