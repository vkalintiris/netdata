// SPDX-License-Identifier: GPL-3.0-or-later
//! The counters of network interfaces, from the table of `IFMIB_IFDATA`.
//!
//! `getifaddrs()` and the list of the routing `sysctl()` are not used: for a program that is not one of Apple's, the kernel
//! cuts the counters of bytes there to 32 bits and rounds them down to 1 KiB.

use std::io;

use super::sysctl::{self, structures_in};
use crate::unix::bsd::sysctl::kernel_structures;

kernel_structures!(libc::ifmibdata);

/// An interface and what it counted since it exists. The counters are of 64 bits, but for `output_drops` of 32.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Interface {
    pub name: String,
    /// Another one after the interface went and came again.
    pub index: u32,
    pub received_bytes: u64,
    pub sent_bytes: u64,
    pub received_packets: u64,
    pub sent_packets: u64,
    pub received_multicast: u64,
    pub sent_multicast: u64,
    pub input_errors: u64,
    pub output_errors: u64,
    pub collisions: u64,
    pub input_drops: u64,
    /// Dropped from the queue of what is to be sent.
    pub output_drops: u64,
}

/// `None` when there is no interface with this index any more.
fn read(name: String, index: u32) -> io::Result<Option<Interface>> {
    let numbers = [
        libc::CTL_NET,
        libc::PF_LINK,
        libc::NETLINK_GENERIC,
        libc::IFMIB_IFDATA,
        libc::c_int::try_from(index).map_err(io::Error::other)?,
        libc::IFDATA_GENERAL,
    ];
    let value = match sysctl::bytes_of(&numbers) {
        Err(error) if error.raw_os_error() == Some(libc::ENOENT) => return Ok(None),
        value => value?,
    };
    let row: libc::ifmibdata = structures_in(&value)
        .next()
        .ok_or(io::ErrorKind::UnexpectedEof)?;
    let data = row.ifmd_data;
    Ok(Some(Interface {
        name,
        index,
        received_bytes: data.ifi_ibytes,
        sent_bytes: data.ifi_obytes,
        received_packets: data.ifi_ipackets,
        sent_packets: data.ifi_opackets,
        received_multicast: data.ifi_imcasts,
        sent_multicast: data.ifi_omcasts,
        input_errors: data.ifi_ierrors,
        output_errors: data.ifi_oerrors,
        collisions: data.ifi_collisions,
        input_drops: data.ifi_iqdrops,
        output_drops: row.ifmd_snd_drops.into(),
    }))
}

/// All interfaces, also those that are down and the loopback.
pub fn interfaces() -> io::Result<Vec<Interface>> {
    let list = nix::net::if_::if_nameindex()?;
    let mut all = Vec::new();
    for entry in &list {
        let name = entry.name().to_string_lossy().into_owned();
        all.extend(read(name, entry.index())?);
    }
    Ok(all)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_interfaces_of_this_host_have_full_counters() {
        let all = interfaces().unwrap();
        let loopback = all.iter().find(|one| one.name == "lo0").unwrap();
        assert!(loopback.index > 0);
        assert!(read("gone".into(), 60_000).unwrap().is_none());
        // what the kernel cuts for us would all be multiples of 1 KiB
        let cut = |one: &Interface| {
            one.received_bytes.is_multiple_of(1024) && one.sent_bytes.is_multiple_of(1024)
        };
        assert!(!all.iter().all(cut), "{all:?}");
    }
}
