// SPDX-License-Identifier: GPL-3.0-or-later
//! TCP connect over all the addresses of a host (`connect_to_this_ip46` in C): IPv6 and IPv4
//! interleaved, a new one started every 250 ms or as soon as none is pending, first one wins.

use std::future::{Future, poll_fn};
use std::net::SocketAddr;
use std::pin::Pin;
use std::task::Poll;
use std::time::Duration;

use tokio::net::TcpStream;
use tokio::time::Instant;

const ATTEMPT_DELAY: Duration = Duration::from_millis(250);

/// Why no socket could be connected. The names are C's, Cloud may match on them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum SocketError {
    #[error("connection refused")]
    ConnectionRefused,
    #[error("cannot resolve hostname")]
    CannotResolveHostname,
    #[error("timeout")]
    Timeout,
}

/// Connects to `host:port`. Resolving may take `timeout`, and connecting as long again.
///
/// `ipv4_only` is memory between calls: it is set when an IPv6 address was still connecting at the
/// deadline, and while set IPv6 addresses are skipped.
pub(crate) async fn connect(
    host: &str,
    port: u16,
    timeout: Duration,
    ipv4_only: &mut bool,
) -> Result<TcpStream, SocketError> {
    let addresses = resolved(tokio::net::lookup_host((host, port)), timeout).await?;
    let addresses = interleave(addresses, *ipv4_only);
    connect_any(addresses, timeout, ipv4_only).await
}

/// The resolver of the system has limits of its own, which can add up to minutes.
async fn resolved(
    lookup: impl Future<Output = std::io::Result<impl Iterator<Item = SocketAddr>>>,
    timeout: Duration,
) -> Result<Vec<SocketAddr>, SocketError> {
    match tokio::time::timeout(timeout, lookup).await {
        Ok(Ok(addresses)) => Ok(addresses.collect()),
        Ok(Err(_)) => Err(SocketError::CannotResolveHostname),
        Err(_) => {
            tracing::error!("the name servers did not answer in {timeout:?}");
            Err(SocketError::CannotResolveHostname)
        }
    }
}

/// Alternates the address families, starting with the family of the first address.
fn interleave(addresses: Vec<SocketAddr>, ipv4_only: bool) -> Vec<SocketAddr> {
    let usable: Vec<_> = addresses
        .into_iter()
        .filter(|a| !(ipv4_only && a.is_ipv6()))
        .collect();
    let v6_first = usable.first().is_some_and(SocketAddr::is_ipv6);
    let (v6, v4): (Vec<_>, Vec<_>) = usable.into_iter().partition(SocketAddr::is_ipv6);
    let (first, second) = if v6_first { (v6, v4) } else { (v4, v6) };

    let mut result = Vec::with_capacity(first.len() + second.len());
    let (mut first, mut second) = (first.into_iter(), second.into_iter());
    loop {
        let (a, b) = (first.next(), second.next());
        if a.is_none() && b.is_none() {
            return result;
        }
        result.extend(a.into_iter().chain(b));
    }
}

type Attempt = Pin<Box<dyn Future<Output = std::io::Result<TcpStream>> + Send>>;

async fn connect_any(
    addresses: Vec<SocketAddr>,
    timeout: Duration,
    ipv4_only: &mut bool,
) -> Result<TcpStream, SocketError> {
    let deadline = Instant::now() + timeout;
    let mut pending: Vec<(SocketAddr, Attempt)> = Vec::new();
    let mut remaining = addresses.into_iter().peekable();
    let mut next_start = Instant::now();

    loop {
        if remaining.peek().is_some()
            && (pending.is_empty() || Instant::now() >= next_start)
            && let Some(address) = remaining.next()
        {
            pending.push((address, Box::pin(TcpStream::connect(address))));
            next_start = Instant::now() + ATTEMPT_DELAY;
        }
        if pending.is_empty() {
            return Err(SocketError::ConnectionRefused);
        }

        let wake = if remaining.peek().is_some() {
            deadline.min(next_start)
        } else {
            deadline
        };
        let finished = poll_fn(|cx| {
            for (i, (_, attempt)) in pending.iter_mut().enumerate() {
                if let Poll::Ready(result) = attempt.as_mut().poll(cx) {
                    return Poll::Ready((i, result));
                }
            }
            Poll::Pending
        });

        match tokio::time::timeout_at(wake, finished).await {
            Ok((_, Ok(stream))) => return Ok(stream),
            Ok((i, Err(error))) => {
                let (address, _) = pending.swap_remove(i);
                tracing::error!("failed to connect to {address}: {error}");
                // a failure starts the next address right away
                next_start = Instant::now();
            }
            Err(_) if Instant::now() >= deadline => {
                if pending.iter().any(|(a, _)| a.is_ipv6()) {
                    *ipv4_only = true;
                }
                return Err(SocketError::Timeout);
            }
            Err(_) => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn address(text: &str) -> SocketAddr {
        text.parse().unwrap()
    }

    #[test]
    fn families_alternate_starting_with_the_first() {
        let list = ["[::1]:1", "[::2]:1", "[::3]:1", "1.0.0.1:1", "1.0.0.2:1"]
            .map(address)
            .to_vec();
        let expected = ["[::1]:1", "1.0.0.1:1", "[::2]:1", "1.0.0.2:1", "[::3]:1"]
            .map(address)
            .to_vec();
        assert_eq!(interleave(list.clone(), false), expected);
        assert_eq!(
            interleave(list, true),
            ["1.0.0.1:1", "1.0.0.2:1"].map(address).to_vec()
        );
    }

    #[tokio::test]
    async fn a_refused_address_does_not_stop_the_next() {
        let closed = {
            let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            listener.local_addr().unwrap()
        };
        let open = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let open_address = open.local_addr().unwrap();
        let mut ipv4_only = false;

        let stream = connect_any(
            vec![closed, open_address],
            Duration::from_secs(5),
            &mut ipv4_only,
        )
        .await
        .unwrap();
        assert_eq!(stream.peer_addr().unwrap(), open_address);

        let error = connect_any(vec![closed], Duration::from_secs(5), &mut ipv4_only).await;
        assert_eq!(error.err(), Some(SocketError::ConnectionRefused));
        assert!(!ipv4_only);
    }

    #[tokio::test]
    async fn an_ipv6_address_connects() {
        let listener = std::net::TcpListener::bind("[::1]:0");
        if !nd_test::has("IPv6", listener.is_ok()) {
            return;
        }
        let listener = listener.unwrap();
        let port = listener.local_addr().unwrap().port();
        let mut ipv4_only = false;
        let stream = connect("::1", port, Duration::from_secs(5), &mut ipv4_only)
            .await
            .unwrap();
        assert!(stream.peer_addr().unwrap().is_ipv6());
        // remembering an earlier IPv6 timeout leaves no address to try
        ipv4_only = true;
        let error = connect("::1", port, Duration::from_secs(5), &mut ipv4_only).await;
        assert_eq!(error.err(), Some(SocketError::ConnectionRefused));
    }

    #[tokio::test(start_paused = true)]
    async fn name_servers_that_do_not_answer_are_left_at_the_limit() {
        let silent = std::future::pending::<std::io::Result<std::vec::IntoIter<SocketAddr>>>();
        let begin = Instant::now();
        let error = resolved(silent, Duration::from_secs(5)).await;
        assert_eq!(error.err(), Some(SocketError::CannotResolveHostname));
        assert_eq!(begin.elapsed(), Duration::from_secs(5));
    }

    #[tokio::test]
    async fn a_host_that_cannot_be_resolved_is_reported_as_such() {
        let mut ipv4_only = false;
        // too long for a name, so nobody is asked; an empty one is this computer on Windows
        let name = "a".repeat(300);
        let error = connect(&name, 1, Duration::from_secs(5), &mut ipv4_only).await;
        assert_eq!(error.err(), Some(SocketError::CannotResolveHostname));
    }
}
