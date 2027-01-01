// SPDX-License-Identifier: GPL-3.0-or-later
//! The counters of TCP and UDP of macOS, numbers of 32 bits, which start again at zero when they are full. The kernel
//! gives those of TCP only to root. It does not count the connections that are established, so they are looked for.

use std::io;
use std::sync::Once;

use local_sockets::{Directions, ProcessDetails, Protocol, Query, State};
use nd_sys::macos::protocols;

use super::network_protocols::{Numbers, Transports};

pub(super) fn read() -> io::Result<Transports> {
    static REFUSED: Once = Once::new();
    let tcp = match protocols::tcp() {
        Ok(tcp) => Some(tcp.head),
        Err(error) if error.kind() == io::ErrorKind::PermissionDenied => {
            REFUSED.call_once(|| tracing::warn!("no statistics of TCP: {error}"));
            None
        }
        Err(error) => return Err(error),
    };
    let tcp = match tcp {
        Some(tcp) => Some(Numbers {
            received: tcp.rcvtotal,
            sent: tcp.sndtotal,
            errors: tcp.conndrops,
            active: tcp.connattempt,
            established: established()?,
            passive: tcp.accepts,
            reset: tcp.drops,
            retransmitted: tcp.sndrexmitpack,
            no_port: 0,
        }),
        None => None,
    };
    let udp = protocols::udp()?;
    Ok(Transports {
        tcp,
        udp: Numbers {
            received: udp.ipackets,
            sent: udp.opackets,
            // not `nosum`: a datagram without a checksum is no error
            errors: udp.hdrops + udp.badlen + udp.badsum,
            no_port: udp.noport,
            ..Numbers::default()
        },
    })
}

/// The established connections of TCP that processes have, each once.
fn established() -> io::Result<u64> {
    let query = Query {
        udp4: false,
        udp6: false,
        // of all directions, since a connection is the same in all of them
        directions: Directions {
            listen: false,
            inbound: true,
            outbound: true,
            local: true,
        },
        processes: ProcessDetails::default(),
        ..Query::everything()
    };
    let sockets = query.run().map_err(io::Error::other)?.sockets;
    let established = sockets.iter().filter(|socket| {
        socket.entry.protocol == Protocol::Tcp && socket.entry.state == State::Established
    });
    Ok(established.count() as u64)
}

/// A counter that went back was full. Also right for sums of counters.
pub(super) fn increase(new: u64, old: u64) -> u64 {
    (new as u32).wrapping_sub(old as u32).into()
}

#[cfg(test)]
mod tests {
    use std::net::{TcpListener, TcpStream};

    use super::*;

    #[test]
    fn a_counter_that_is_full_starts_again() {
        let full = u64::from(u32::MAX);
        assert_eq!(increase(3, full - 1), 5);
        assert_eq!(increase(10, 4), 6);
        // a sum of two of them, one of which started again
        assert_eq!(increase(full + 2, full + full), 3);
    }

    #[test]
    fn connections_are_counted() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let _caller = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let _accepted = listener.accept().unwrap();
        // both ends
        assert!(established().unwrap() >= 2);
    }
}
