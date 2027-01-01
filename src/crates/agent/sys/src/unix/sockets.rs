// SPDX-License-Identifier: GPL-3.0-or-later
//! Sockets of the network.

use std::io;
use std::os::fd::AsFd;

use nix::sys::socket::{setsockopt, sockopt};

/// Lets a socket have an address although connections of an earlier listener there still close, as after a restart. To be
/// called before it is bound.
///
/// While another socket listens at the address, TCP refuses it all the same: there are never two. Of UDP this is not
/// true: Linux gives the address to every socket that has asked for this, and the last one gets the datagrams.
pub fn reuse_closing_address(socket: &impl AsFd) -> io::Result<()> {
    Ok(setsockopt(socket, sockopt::ReuseAddr, &true)?)
}
