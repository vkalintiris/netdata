// SPDX-License-Identifier: GPL-3.0-or-later
//! The network adapters.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::{io, ptr};

use windows_sys::Win32::Foundation::{ERROR_BUFFER_OVERFLOW, ERROR_NO_DATA, ERROR_SUCCESS};
use windows_sys::Win32::NetworkManagement::IpHelper::{
    GAA_FLAG_INCLUDE_ALL_INTERFACES, GAA_FLAG_SKIP_ANYCAST, GAA_FLAG_SKIP_DNS_SERVER,
    GAA_FLAG_SKIP_MULTICAST, GetAdaptersAddresses, IP_ADAPTER_ADDRESSES_LH,
};
use windows_sys::Win32::Networking::WinSock::{
    AF_INET, AF_INET6, AF_UNSPEC, SOCKADDR, SOCKADDR_IN, SOCKADDR_IN6,
};

use super::text::from_pointer;

/// A network adapter, real or virtual.
#[derive(Clone, Debug)]
pub struct Adapter {
    /// Of its driver, as the performance counters name it, but for a few characters.
    pub description: String,
    /// What users see and can change: `Ethernet 2`.
    pub friendly_name: String,
    /// `IF_OPER_STATUS`: 1 is up, 2 is down.
    pub oper_status: i32,
    pub mtu: u32,
    /// Its number in the routes of IPv4; 0 when it has no IPv4.
    pub index: u32,
    /// In the order of Windows.
    pub addresses: Vec<IpAddr>,
}

/// All adapters, also those that no protocol uses.
pub fn network_adapters() -> io::Result<Vec<Adapter>> {
    const FLAGS: u32 = GAA_FLAG_SKIP_ANYCAST
        | GAA_FLAG_SKIP_MULTICAST
        | GAA_FLAG_SKIP_DNS_SERVER
        | GAA_FLAG_INCLUDE_ALL_INTERFACES;
    // what the documentation advises to start with
    let mut size: u32 = 15_000;
    // adapters can appear between two calls
    for _ in 0..5 {
        // the entries hold pointers
        let mut buffer = vec![0u64; (size as usize).div_ceil(size_of::<u64>())];
        let first = buffer.as_mut_ptr().cast::<IP_ADAPTER_ADDRESSES_LH>();
        // SAFETY: the buffer has room for `size` bytes and is aligned for the entries
        let status = unsafe {
            GetAdaptersAddresses(AF_UNSPEC.into(), FLAGS, ptr::null(), first, &raw mut size)
        };
        match status {
            ERROR_SUCCESS => {
                // SAFETY: the call succeeded, and the buffer lives until the end of this block
                return Ok(unsafe { entries(first) });
            }
            ERROR_NO_DATA => return Ok(Vec::new()),
            ERROR_BUFFER_OVERFLOW => {}
            error => return Err(io::Error::from_raw_os_error(error.cast_signed())),
        }
    }
    Err(io::Error::other("the network adapters keep changing"))
}

/// # Safety
/// `next` is the first of a list that `GetAdaptersAddresses` wrote, and is still there.
unsafe fn entries(mut next: *const IP_ADAPTER_ADDRESSES_LH) -> Vec<Adapter> {
    let mut adapters = Vec::new();
    // SAFETY: each entry leads to the next one in the same buffer, and the last one to null
    while let Some(entry) = unsafe { next.as_ref() } {
        adapters.push(Adapter {
            // SAFETY: the text is in the buffer and ends in zero
            description: unsafe { from_pointer(entry.Description) },
            // SAFETY: as above
            friendly_name: unsafe { from_pointer(entry.FriendlyName) },
            oper_status: entry.OperStatus,
            mtu: entry.Mtu,
            // SAFETY: the other member of the union is one number in the same place, so any bytes will do
            index: unsafe { entry.Anonymous1.Anonymous.IfIndex },
            // SAFETY: the list of the addresses is in the buffer too
            addresses: unsafe { addresses(entry) },
        });
        next = entry.Next;
    }
    adapters
}

/// # Safety
/// The entry is one that `GetAdaptersAddresses` wrote, and its buffer is still there.
unsafe fn addresses(adapter: &IP_ADAPTER_ADDRESSES_LH) -> Vec<IpAddr> {
    let mut addresses = Vec::new();
    let mut next = adapter.FirstUnicastAddress;
    // SAFETY: each address leads to the next one in the same buffer, and the last one to null
    while let Some(entry) = unsafe { next.as_ref() } {
        // SAFETY: a socket address, in the buffer, is as large as its family says
        addresses.extend(unsafe { ip(entry.Address.lpSockaddr) });
        next = entry.Next;
    }
    addresses
}

/// # Safety
/// The address is null or that of a socket address as large as its family says.
unsafe fn ip(address: *const SOCKADDR) -> Option<IpAddr> {
    // SAFETY: the caller vouches for the address and its size. All members of the unions are bytes in the order of the network
    unsafe {
        match address.as_ref()?.sa_family {
            AF_INET => {
                let address = address.cast::<SOCKADDR_IN>().read_unaligned();
                Some(Ipv4Addr::from(address.sin_addr.S_un.S_addr.to_ne_bytes()).into())
            }
            AF_INET6 => {
                let address = address.cast::<SOCKADDR_IN6>().read_unaligned();
                Some(Ipv6Addr::from(address.sin6_addr.u.Byte).into())
            }
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_loopback_is_an_adapter_that_is_up() {
        let adapters = network_adapters().unwrap();
        assert!(adapters.iter().any(|adapter| {
            adapter.description.contains("Loopback")
                && !adapter.friendly_name.is_empty()
                && adapter.oper_status == 1
                && adapter.mtu > 0
                && adapter.index == 1
                && adapter.addresses.contains(&Ipv4Addr::LOCALHOST.into())
        }));
    }
}
