// SPDX-License-Identifier: GPL-3.0-or-later
//! The counters of TCP and UDP of FreeBSD, numbers of 64 bits.

use std::io;

use nd_sys::freebsd::protocols;

use super::network_protocols::{Numbers, Transports};

pub(super) fn read() -> io::Result<Transports> {
    let (tcp, udp) = (protocols::tcp()?.head, protocols::udp()?);
    Ok(Transports {
        tcp: Some(Numbers {
            received: tcp.rcvtotal,
            sent: tcp.sndtotal,
            errors: tcp.conndrops,
            active: tcp.connattempt,
            established: protocols::tcp_established()?,
            passive: tcp.accepts,
            reset: tcp.drops,
            retransmitted: tcp.sndrexmitpack,
            no_port: 0,
        }),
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

/// Zero for a counter that went back.
pub(super) fn increase(new: u64, old: u64) -> u64 {
    new.saturating_sub(old)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_counter_that_went_back_says_nothing() {
        assert_eq!(increase(10, 4), 6);
        assert_eq!(increase(4, 5), 0);
    }
}
