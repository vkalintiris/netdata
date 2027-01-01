// SPDX-License-Identifier: GPL-3.0-or-later
//! The part of the crate for Windows; `unix.rs` has the same names.

use std::{io, net::IpAddr, path::Path};

use tokio::net::TcpStream;

/// The index of a network interface by its name, as `Ethernet 2`, or by the number itself, which Windows users write.
pub(crate) fn interface_index(name: &str) -> Option<u32> {
    nd_sys::interface_index(name).or_else(|| name.parse().ok())
}

/// There are no local sockets to connect to. The type only makes the two systems alike: none is ever made.
pub(crate) async fn connect_local(path: &Path) -> io::Result<TcpStream> {
    tracing::error!(
        "STREAM [send]: '{}' is a local socket, which is not supported on Windows: give the parent as host:port",
        path.display()
    );
    Err(io::ErrorKind::Unsupported.into())
}

/// The name of the network interface with this address, as the user sees it. It tells the parent which uplink of a
/// machine with several is used.
pub(crate) fn interface_of(address: IpAddr) -> Option<String> {
    let address = address.to_canonical();
    let adapters = nd_sys::windows::network_adapters().ok()?;
    adapters
        .into_iter()
        .find(|adapter| adapter.addresses.contains(&address))
        .map(|adapter| adapter.friendly_name)
}
