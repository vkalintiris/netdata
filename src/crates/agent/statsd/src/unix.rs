// SPDX-License-Identifier: GPL-3.0-or-later
//! What statsd asks of a Unix system: its unix socket and the services database.

use std::{future::Future, io, path::Path, sync::Arc, time::Duration};

use parking_lot::Mutex;
use socket2::{Domain, Socket, Type};
use tokio::{net::UnixListener, sync::Semaphore, task::JoinSet};

use crate::{
    aggregator::Statsd,
    server::{accept_failed, serve},
};

pub(crate) struct UnixSocket(std::os::unix::net::UnixListener);

pub(crate) fn open_unix(path: &str, backlog: i32) -> io::Result<UnixSocket> {
    let socket = Socket::new(Domain::UNIX, Type::STREAM, None)?;
    socket.set_nonblocking(true)?;
    // the daemon is who it runs as already
    let place = nd_files::make_place_for_socket(Path::new(path), None)?;
    place.bind(&socket)?;
    if let Err(e) = place.open_to_all() {
        tracing::error!("STATSD: cannot let all users write to '{path}': {e}");
    }
    socket.listen(backlog)?;
    Ok(UnixSocket(socket.into()))
}

/// Accepts the clients of the socket until the future is dropped.
pub(crate) fn serve_unix(
    socket: UnixSocket,
    statsd: Arc<Mutex<Statsd>>,
    streams: Arc<Semaphore>,
    idle: Option<Duration>,
) -> io::Result<impl Future<Output = ()> + Send> {
    let listener = UnixListener::from_std(socket.0)?;
    Ok(async move {
        let mut connections = JoinSet::new();
        loop {
            tokio::select! {
                accepted = listener.accept() => match accepted {
                    Ok((stream, _)) => serve(&mut connections, stream, &statsd, &streams, idle),
                    Err(e) => accept_failed(e).await,
                },
                Some(_) = connections.join_next() => {}
            }
        }
    })
}

/// The text of the services database.
pub(crate) fn services_database() -> String {
    std::fs::read_to_string("/etc/services").unwrap_or_default()
}
