// SPDX-License-Identifier: GPL-3.0-or-later
//! The four tables of sockets with their processes, as `netstat -ano` reads them. No rights are needed.
#![allow(unsafe_code)]

use std::ffi::c_void;
use std::io;
use std::mem::offset_of;
use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr};

use windows_sys::Win32::Foundation::{ERROR_INSUFFICIENT_BUFFER, NO_ERROR};
use windows_sys::Win32::NetworkManagement::IpHelper::{
    GetExtendedTcpTable, GetExtendedUdpTable, MIB_TCP6ROW_OWNER_MODULE, MIB_TCP6TABLE_OWNER_MODULE,
    MIB_TCPROW_OWNER_MODULE, MIB_TCPTABLE_OWNER_MODULE, MIB_UDP6ROW_OWNER_MODULE,
    MIB_UDP6TABLE_OWNER_MODULE, MIB_UDPROW_OWNER_MODULE, MIB_UDPTABLE_OWNER_MODULE,
    TCP_TABLE_OWNER_MODULE_ALL, UDP_TABLE_OWNER_MODULE,
};
use windows_sys::Win32::Networking::WinSock::{AF_INET, AF_INET6};

use super::mib::Row;
use crate::Protocol;

/// The table of a busy host grows between the question for its size and the next one; not for ever.
const TRIES: usize = 16;

pub fn tcp4() -> io::Result<Vec<Row>> {
    let rows = read::<MIB_TCPROW_OWNER_MODULE>(
        offset_of!(MIB_TCPTABLE_OWNER_MODULE, table),
        // SAFETY: `read` gives a buffer of the size that it tells
        |table, size| unsafe {
            GetExtendedTcpTable(
                table,
                size,
                0,
                AF_INET.into(),
                TCP_TABLE_OWNER_MODULE_ALL,
                0,
            )
        },
    )?;
    Ok(rows
        .iter()
        .map(|row| Row {
            protocol: Protocol::Tcp,
            local: v4(row.dwLocalAddr, row.dwLocalPort),
            remote: v4(row.dwRemoteAddr, row.dwRemotePort),
            state: row.dwState,
            pid: row.dwOwningPid,
            created: row.liCreateTimestamp.cast_unsigned(),
        })
        .collect())
}

pub fn tcp6() -> io::Result<Vec<Row>> {
    let rows = read::<MIB_TCP6ROW_OWNER_MODULE>(
        offset_of!(MIB_TCP6TABLE_OWNER_MODULE, table),
        // SAFETY: `read` gives a buffer of the size that it tells
        |table, size| unsafe {
            GetExtendedTcpTable(
                table,
                size,
                0,
                AF_INET6.into(),
                TCP_TABLE_OWNER_MODULE_ALL,
                0,
            )
        },
    )?;
    Ok(rows
        .iter()
        .map(|row| Row {
            protocol: Protocol::Tcp,
            local: v6(row.ucLocalAddr, row.dwLocalPort),
            remote: v6(row.ucRemoteAddr, row.dwRemotePort),
            state: row.dwState,
            pid: row.dwOwningPid,
            created: row.liCreateTimestamp.cast_unsigned(),
        })
        .collect())
}

pub fn udp4() -> io::Result<Vec<Row>> {
    let rows = read::<MIB_UDPROW_OWNER_MODULE>(
        offset_of!(MIB_UDPTABLE_OWNER_MODULE, table),
        // SAFETY: `read` gives a buffer of the size that it tells
        |table, size| unsafe {
            GetExtendedUdpTable(table, size, 0, AF_INET.into(), UDP_TABLE_OWNER_MODULE, 0)
        },
    )?;
    Ok(rows
        .iter()
        .map(|row| Row {
            protocol: Protocol::Udp,
            local: v4(row.dwLocalAddr, row.dwLocalPort),
            remote: v4(0, 0),
            state: 0,
            pid: row.dwOwningPid,
            created: row.liCreateTimestamp.cast_unsigned(),
        })
        .collect())
}

pub fn udp6() -> io::Result<Vec<Row>> {
    let rows = read::<MIB_UDP6ROW_OWNER_MODULE>(
        offset_of!(MIB_UDP6TABLE_OWNER_MODULE, table),
        // SAFETY: `read` gives a buffer of the size that it tells
        |table, size| unsafe {
            GetExtendedUdpTable(table, size, 0, AF_INET6.into(), UDP_TABLE_OWNER_MODULE, 0)
        },
    )?;
    Ok(rows
        .iter()
        .map(|row| Row {
            protocol: Protocol::Udp,
            local: v6(row.ucLocalAddr, row.dwLocalPort),
            remote: v6([0; 16], 0),
            state: 0,
            pid: row.dwOwningPid,
            created: row.liCreateTimestamp.cast_unsigned(),
        })
        .collect())
}

/// The address and the port lie in memory as on the wire.
fn v4(address: u32, port: u32) -> SocketAddr {
    let address = Ipv4Addr::from(address.to_ne_bytes());
    SocketAddr::from((address, u16::from_be(port as u16)))
}

fn v6(address: [u8; 16], port: u32) -> SocketAddr {
    let address = Ipv6Addr::from(address);
    SocketAddr::from((address, u16::from_be(port as u16)))
}

/// The rows of a table: a count, and at `first` the rows. `ask` fills a buffer of the size that it is told, or tells the
/// size that it needs.
fn read<R: Copy>(
    first: usize,
    mut ask: impl FnMut(*mut c_void, *mut u32) -> u32,
) -> io::Result<Vec<R>> {
    // aligned for every row
    let mut buffer = vec![0u64; 2048];
    for _ in 0..TRIES {
        let bytes = size_of_val(buffer.as_slice());
        let mut size = u32::try_from(bytes).unwrap_or(u32::MAX);
        match ask(buffer.as_mut_ptr().cast(), &raw mut size) {
            NO_ERROR => {
                let count = buffer.first().map_or(0, |word| *word as u32) as usize;
                let count = count.min(bytes.saturating_sub(first) / size_of::<R>());
                // SAFETY: the rows are within the buffer, which is aligned for them, and any bytes make a row
                let rows = unsafe {
                    let rows = buffer.as_ptr().cast::<u8>().add(first).cast::<R>();
                    std::slice::from_raw_parts(rows, count)
                };
                return Ok(rows.to_vec());
            }
            ERROR_INSUFFICIENT_BUFFER => {
                let needed = size as usize + size as usize / 4;
                buffer.resize(needed.max(bytes).div_ceil(size_of::<u64>()), 0);
            }
            error => return Err(io::Error::from_raw_os_error(error.cast_signed())),
        }
    }
    Err(io::Error::other(
        "the table of sockets grows faster than it can be read",
    ))
}
