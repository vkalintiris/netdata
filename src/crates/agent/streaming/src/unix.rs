// SPDX-License-Identifier: GPL-3.0-or-later
//! The part of the crate for Unix; `windows.rs` has the same names.

use std::{io, net::IpAddr, path::Path};

pub(crate) use nd_sys::interface_index;
use tokio::net::UnixStream;

/// A connection to the local socket of a parent.
pub(crate) async fn connect_local(path: &Path) -> io::Result<UnixStream> {
    UnixStream::connect(path).await
}

/// The network interface with this address. It tells the parent which uplink of a machine with several is used.
pub(crate) fn interface_of(address: IpAddr) -> Option<String> {
    nix::ifaddrs::getifaddrs().ok()?.find_map(|entry| {
        let of = entry.address?;
        let ip = match (of.as_sockaddr_in(), of.as_sockaddr_in6()) {
            (Some(v4), _) => IpAddr::V4(v4.ip()),
            (_, Some(v6)) => IpAddr::V6(v6.ip()),
            _ => return None,
        };
        (ip == address.to_canonical()).then_some(entry.interface_name)
    })
}
