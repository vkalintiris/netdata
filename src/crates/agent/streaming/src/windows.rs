// SPDX-License-Identifier: GPL-3.0-or-later
//! The part of the crate for Windows; `unix.rs` has the same names.

use std::{
    io,
    net::{IpAddr, Ipv4Addr, Ipv6Addr},
    path::Path,
};

use tokio::net::TcpStream;
use windows_sys::Win32::{
    Foundation::{ERROR_BUFFER_OVERFLOW, ERROR_SUCCESS},
    NetworkManagement::IpHelper::{
        GAA_FLAG_SKIP_ANYCAST, GAA_FLAG_SKIP_DNS_SERVER, GAA_FLAG_SKIP_MULTICAST,
        GetAdaptersAddresses, IP_ADAPTER_ADDRESSES_LH,
    },
    Networking::WinSock::{AF_INET, AF_INET6, AF_UNSPEC, SOCKADDR, SOCKADDR_IN, SOCKADDR_IN6},
};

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
    let flags = GAA_FLAG_SKIP_ANYCAST | GAA_FLAG_SKIP_MULTICAST | GAA_FLAG_SKIP_DNS_SERVER;
    let mut size: u32 = 16 * 1024;
    // the list can grow between the question for its size and the next one
    for _ in 0..3 {
        // of u64 for the alignment of the entries
        let mut buffer = vec![0u64; (size as usize).div_ceil(8)];
        let first = buffer.as_mut_ptr().cast::<IP_ADAPTER_ADDRESSES_LH>();
        // SAFETY: the buffer has `size` bytes, and no reserved argument is given
        let result = unsafe {
            GetAdaptersAddresses(
                u32::from(AF_UNSPEC),
                flags,
                std::ptr::null(),
                first,
                &mut size,
            )
        };
        match result {
            // SAFETY: on success the list starts at `first`, and lives in the buffer
            ERROR_SUCCESS => return unsafe { find(first, address) },
            ERROR_BUFFER_OVERFLOW => {}
            _ => return None,
        }
    }
    None
}

/// # Safety
///
/// `adapter` must be the start of a list that `GetAdaptersAddresses` filled, which is still there.
unsafe fn find(mut adapter: *const IP_ADAPTER_ADDRESSES_LH, address: IpAddr) -> Option<String> {
    // SAFETY: every pointer of the list leads to an entry of it, or is null
    while let Some(entry) = unsafe { adapter.as_ref() } {
        let mut unicast = entry.FirstUnicastAddress;
        // SAFETY: as above
        while let Some(one) = unsafe { unicast.as_ref() } {
            // SAFETY: the address of an entry is a socket address of its family
            if unsafe { ip(one.Address.lpSockaddr) } == Some(address) {
                // SAFETY: the name of an adapter ends in zero
                return unsafe { name(entry.FriendlyName) };
            }
            unicast = one.Next;
        }
        adapter = entry.Next;
    }
    None
}

/// # Safety
///
/// `address` must be null or a socket address as large as its family says.
unsafe fn ip(address: *const SOCKADDR) -> Option<IpAddr> {
    // SAFETY: the caller vouches for the pointer and its size
    unsafe {
        match address.as_ref()?.sa_family {
            AF_INET => {
                let address = address.cast::<SOCKADDR_IN>().read_unaligned();
                // in the order of the network
                let bytes = address.sin_addr.S_un.S_addr.to_ne_bytes();
                Some(Ipv4Addr::from(bytes).into())
            }
            AF_INET6 => {
                let address = address.cast::<SOCKADDR_IN6>().read_unaligned();
                Some(Ipv6Addr::from(address.sin6_addr.u.Byte).into())
            }
            _ => None,
        }
    }
}

/// # Safety
///
/// `text` must be null or point at UTF-16 that ends in zero.
unsafe fn name(text: *const u16) -> Option<String> {
    if text.is_null() {
        return None;
    }
    // SAFETY: the text goes on up to its zero, which is not passed
    let text = unsafe {
        let length = (0..).take_while(|&at| *text.add(at) != 0).count();
        std::slice::from_raw_parts(text, length)
    };
    String::from_utf16(text).ok()
}
