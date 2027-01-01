// SPDX-License-Identifier: GPL-3.0-or-later
//! The socket of a child: its addresses, and how the kernel finds out that the child is gone.

use std::{io, net::SocketAddr, time::Duration};

use nd_stream_proto::conf::Keepalive;
use socket2::{SockRef, TcpKeepalive};

use crate::send::Ends;

const PROBE_EVERY: Duration = Duration::from_secs(10);
const PROBES: u32 = 3;
const IDLE_MIN: u32 = 30;
const IDLE_MAX: u32 = 3600;

/// None for a local socket.
pub(super) fn ends<'a>(socket: impl Into<SockRef<'a>>) -> Option<Ends> {
    let socket = socket.into();
    let plain = |address: socket2::SockAddr| {
        let address = address.as_socket()?;
        Some(SocketAddr::new(address.ip().to_canonical(), address.port()))
    };
    Some(Ends {
        local: plain(socket.local_addr().ok()?)?,
        peer: plain(socket.peer_addr().ok()?)?,
    })
}

/// How long the connection may be silent before the kernel asks the child. None switches that off.
pub(super) fn keepalive_idle(conf: Keepalive, update_every: Option<u32>) -> Option<u32> {
    match conf {
        Keepalive::Off => None,
        Keepalive::Idle(seconds) => Some(seconds),
        Keepalive::Auto => Some(
            update_every
                .map_or(IDLE_MIN, |every| every.div_ceil(2))
                .clamp(IDLE_MIN, IDLE_MAX),
        ),
    }
}

pub(super) fn set_keepalive<'a>(
    socket: impl Into<SockRef<'a>>,
    idle: Option<u32>,
) -> io::Result<()> {
    let socket = socket.into();
    let Some(idle) = idle else {
        return socket.set_keepalive(false);
    };
    socket.set_tcp_keepalive(
        &TcpKeepalive::new()
            .with_time(Duration::from_secs(idle.into()))
            .with_interval(PROBE_EVERY)
            .with_retries(PROBES),
    )
}

#[cfg(test)]
mod tests {
    use std::net::{TcpListener, TcpStream};

    use super::*;

    #[test]
    fn the_kernel_gets_the_keepalive() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let stream = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let options = SockRef::from(&stream);
        set_keepalive(&stream, Some(77)).unwrap();
        assert!(options.keepalive().unwrap());
        // Windows does not tell its times
        #[cfg(unix)]
        {
            let idle = options.tcp_keepalive_time().unwrap();
            assert_eq!(idle, Duration::from_secs(77));
            assert_eq!(options.tcp_keepalive_interval().unwrap(), PROBE_EVERY);
            assert_eq!(options.tcp_keepalive_retries().unwrap(), PROBES);
        }
        set_keepalive(&stream, None).unwrap();
        assert!(!options.keepalive().unwrap());
        assert_eq!(ends(&stream).unwrap().peer, listener.local_addr().unwrap());
    }

    #[test]
    fn slow_children_are_asked_less_often() {
        let auto = |every| keepalive_idle(Keepalive::Auto, every);
        assert_eq!(auto(None), Some(30));
        assert_eq!(auto(Some(1)), Some(30));
        assert_eq!(auto(Some(61)), Some(31));
        assert_eq!(auto(Some(100_000)), Some(3600));
        assert_eq!(keepalive_idle(Keepalive::Idle(5), Some(1)), Some(5));
        assert_eq!(keepalive_idle(Keepalive::Off, Some(1)), None);
    }
}
