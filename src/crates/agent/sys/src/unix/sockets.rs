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

#[cfg(test)]
mod tests {
    use nix::sys::socket::{
        AddressFamily, Backlog, SockFlag, SockType, SockaddrIn, bind, listen, socket,
    };
    use std::net::TcpListener;
    use std::os::fd::AsRawFd;

    use super::*;

    #[test]
    fn two_do_not_listen_at_one_address() {
        // the listeners of the standard library have the option too
        let first = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = first.local_addr().unwrap().port();
        let second = socket(
            AddressFamily::Inet,
            SockType::Stream,
            SockFlag::empty(),
            None,
        )
        .unwrap();
        reuse_closing_address(&second).unwrap();
        let taken = bind(second.as_raw_fd(), &SockaddrIn::new(127, 0, 0, 1, port))
            .and_then(|()| listen(&second, Backlog::new(1).unwrap()));
        assert!(taken.is_err());
    }
}
