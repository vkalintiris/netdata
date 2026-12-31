// SPDX-License-Identifier: GPL-3.0-or-later
//! The interfaces found: one pair of names for each interface of the host.

use std::io::{self, Write};

#[derive(Debug, Default)]
pub struct Pairs(Vec<(Vec<u8>, Vec<u8>)>);

impl Pairs {
    /// `guest` is the name inside the container, or `host` again when it is not known. The first known name stays.
    pub fn add(&mut self, host: &[u8], guest: &[u8]) {
        match self.0.iter_mut().find(|(known, _)| known == host) {
            Some((host, known)) => {
                if known == host {
                    *known = guest.to_vec();
                }
            }
            None => self.0.push((host.to_vec(), guest.to_vec())),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// One line `<host> <guest>` for each, which the daemon reads.
    pub fn write_to(&self, out: &mut dyn Write) -> io::Result<()> {
        for (host, guest) in &self.0 {
            out.write_all(&[host.as_slice(), b" ", guest, b"\n"].concat())?;
        }
        out.flush()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_name_inside_the_container_replaces_only_the_name_of_the_host() {
        let mut pairs = Pairs::default();
        assert!(pairs.is_empty());
        pairs.add(b"vnet0", b"vnet0");
        pairs.add(b"veth1", b"eth0");
        pairs.add(b"vnet0", b"br0_vnet0");
        pairs.add(b"vnet0", b"other");
        pairs.add(b"veth1", b"veth1");
        let mut out = Vec::new();
        pairs.write_to(&mut out).unwrap();
        assert_eq!(out, b"vnet0 br0_vnet0\nveth1 eth0\n");
    }
}
