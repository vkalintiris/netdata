// SPDX-License-Identifier: GPL-3.0-or-later
//! What statsd asks of Windows. There are no unix sockets, see `nd-http`.

use std::{future::Pending, io, sync::Arc, time::Duration};

use parking_lot::Mutex;
use tokio::sync::Semaphore;

use crate::aggregator::Statsd;

/// There is none.
pub(crate) enum UnixSocket {}

pub(crate) fn open_unix(_: &str, _: i32) -> io::Result<UnixSocket> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "unix sockets are not supported on Windows, use an address and a port",
    ))
}

pub(crate) fn serve_unix(
    socket: UnixSocket,
    _: Arc<Mutex<Statsd>>,
    _: Arc<Semaphore>,
    _: Option<Duration>,
) -> io::Result<Pending<()>> {
    match socket {}
}

/// The text of the services database.
pub(crate) fn services_database() -> String {
    std::fs::read_to_string(nd_sys::windows::services_file()).unwrap_or_default()
}
