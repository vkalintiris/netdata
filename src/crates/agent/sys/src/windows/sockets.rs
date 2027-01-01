// SPDX-License-Identifier: GPL-3.0-or-later
//! Sockets of the network.

use std::io;
use std::os::windows::io::{AsRawSocket, AsSocket};

use windows_sys::Win32::Networking::WinSock::{
    SO_EXCLUSIVEADDRUSE, SOCKET, SOL_SOCKET, WSAGetLastError, setsockopt,
};

/// Keeps the address of a socket for it alone. To be called before it is bound.
///
/// The option that Unix has for this would let any other program take the address while this socket listens, and nobody
/// needs it here: an address whose connections still close can be had without it. Only while the connections of an earlier
/// listener are open can it be refused, so a start soon after a stop may have to try again.
pub fn reuse_closing_address(socket: &impl AsSocket) -> io::Result<()> {
    let yes = 1i32;
    let handle = socket.as_socket().as_raw_socket() as SOCKET;
    // SAFETY: the socket is open while it is borrowed, and the option is one integer
    let result = unsafe {
        setsockopt(
            handle,
            SOL_SOCKET,
            SO_EXCLUSIVEADDRUSE,
            (&raw const yes).cast(),
            size_of_val(&yes) as i32,
        )
    };
    if result == 0 {
        return Ok(());
    }
    // SAFETY: always safe to call
    Err(io::Error::from_raw_os_error(unsafe { WSAGetLastError() }))
}
