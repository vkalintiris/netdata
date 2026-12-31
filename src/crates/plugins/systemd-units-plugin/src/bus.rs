// SPDX-License-Identifier: GPL-3.0-or-later
//! A connection to the message bus.
//!
//! The client authenticates here, not in zbus. zbus names its user id, which in a user namespace
//! is not the id that the bus sees on the socket, and the bus refuses it. Without a name the bus
//! takes the id from the socket, as it does for libsystemd.

use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::UnixStream;
use zbus::Connection;
use zbus::address::transport::{Transport, UnixSocket};
use zbus::connection::Builder;

/// The socket that libsystemd uses. zbus would look under `/var/run`.
pub(crate) const DEFAULT_ADDRESS: &str = "unix:path=/run/dbus/system_bus_socket";

const HANDSHAKE_LIMIT: Duration = Duration::from_secs(10);
/// The longest line of a bus that is read; its real ones have some tens of bytes.
const LINE_LIMIT: usize = 512;

/// Connects and says `Hello`, which a bus wants before anything else.
pub(crate) async fn connect(address: &str) -> zbus::Result<Connection> {
    let parsed: zbus::Address = address.parse()?;
    let path = match parsed.transport() {
        Transport::Unix(unix) => match unix.path() {
            UnixSocket::File(path) => path,
            // Not where a system bus is found: left to zbus.
            _ => return Builder::address(address)?.build().await,
        },
        _ => return Builder::address(address)?.build().await,
    };
    let mut stream = UnixStream::connect(path).await?;
    let guid = tokio::time::timeout(HANDSHAKE_LIMIT, authenticate(&mut stream))
        .await
        .map_err(|_| refused("the bus did not finish the authentication in time"))??;
    let bus = Builder::authenticated_socket(stream, guid.as_str())?
        .build()
        .await?;
    bus.call_method(
        Some("org.freedesktop.DBus"),
        "/org/freedesktop/DBus",
        Some("org.freedesktop.DBus"),
        "Hello",
        &(),
    )
    .await?;
    Ok(bus)
}

fn refused(why: impl Into<String>) -> zbus::Error {
    zbus::Error::Handshake(why.into())
}

/// `AUTH EXTERNAL` with no identity: the bus asks for it with `DATA`, and an empty answer means
/// the user of the socket. No file descriptors are negotiated, as none are passed. Returns the
/// id of the server.
async fn authenticate(stream: &mut UnixStream) -> zbus::Result<String> {
    // The protocol starts with a zero byte.
    stream.write_all(b"\0AUTH EXTERNAL\r\n").await?;
    let asked = read_line(stream).await?;
    if asked != "DATA" {
        return Err(refused(format!("the bus answered: {asked}")));
    }
    stream.write_all(b"DATA\r\n").await?;
    let accepted = read_line(stream).await?;
    let Some(guid) = accepted.strip_prefix("OK ") else {
        return Err(refused(format!("the bus answered: {accepted}")));
    };
    stream.write_all(b"BEGIN\r\n").await?;
    Ok(guid.to_string())
}

/// One line without its `\r\n`, read byte by byte so that nothing after it is taken.
async fn read_line(stream: &mut UnixStream) -> zbus::Result<String> {
    let mut line = Vec::new();
    while !line.ends_with(b"\r\n") {
        if line.len() >= LINE_LIMIT {
            return Err(refused("the bus sent a line without an end"));
        }
        line.push(stream.read_u8().await?);
    }
    line.truncate(line.len() - 2);
    Ok(String::from_utf8_lossy(&line).into_owned())
}

#[cfg(test)]
mod tests;
