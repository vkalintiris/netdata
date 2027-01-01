// SPDX-License-Identifier: GPL-3.0-or-later
//! What statsd asks of Windows. There are no unix sockets, see `nd-http`.

use std::{future::Pending, io, path::PathBuf, sync::Arc, time::Duration};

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
    let windows = std::env::var_os("SystemRoot").unwrap_or_else(|| r"C:\Windows".into());
    let file = PathBuf::from(windows).join(r"System32\drivers\etc\services");
    std::fs::read_to_string(file).unwrap_or_default()
}
