// SPDX-License-Identifier: GPL-3.0-or-later

//! Tells the service manager how the manager is doing, as sd_notify(3) does.

use crate::sys::send_to;
use std::ffi::OsString;
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::net::UnixDatagram;
use std::time::{Duration, Instant};

/// Does nothing when no service manager wants to know, as in a container.
#[derive(Default)]
pub struct Service {
    notify: Option<(UnixDatagram, OsString)>,
    watchdog: Option<Watchdog>,
    /// What it did not accept yet, and when to try again.
    unsent: Option<(&'static str, Instant)>,
}

/// The queue of the service manager is short and can be full, above all while the system starts.
const TRY_AGAIN: Duration = Duration::from_millis(500);

struct Watchdog {
    every: Duration,
    next: Instant,
}

impl Service {
    /// `get` returns a variable of the environment of this process.
    pub fn from_env(get: impl Fn(&str) -> Option<OsString>) -> io::Result<Self> {
        let Some(address) = get("NOTIFY_SOCKET").filter(|a| !a.is_empty()) else {
            return Ok(Self::default());
        };
        let number = |name| get(name).and_then(|v| v.to_str()?.parse::<u64>().ok());
        let for_us = number("WATCHDOG_PID").is_none_or(|pid| pid == u64::from(std::process::id()));
        let limit = number("WATCHDOG_USEC").filter(|usec| for_us && *usec > 0);
        Ok(Self {
            notify: Some((UnixDatagram::unbound()?, address)),
            watchdog: limit.map(|usec| Watchdog {
                // Three chances, so one round that is late does not end the Agent.
                every: Duration::from_micros(usec) / 3,
                next: Instant::now(),
            }),
            unsent: None,
        })
    }

    /// Whether there is one that can start this process again.
    pub fn is_managed(&self) -> bool {
        self.notify.is_some()
    }

    pub fn ready(&mut self) {
        self.announce("READY=1");
    }

    pub fn stopping(&mut self) {
        self.announce("STOPPING=1");
    }

    /// Feeds the watchdog when it is time to, and repeats what was not accepted. Returns when to call it next.
    pub fn alive(&mut self, now: Instant) -> Option<Instant> {
        if let Some((state, _)) = self.unsent.filter(|(_, at)| *at <= now) {
            self.unsent = self
                .send(state)
                .is_err()
                .then_some((state, now + TRY_AGAIN));
        }
        let feed = self.watchdog.as_mut().map(|watchdog| {
            let due = watchdog.next <= now;
            if due {
                watchdog.next = now + watchdog.every;
            }
            (due, watchdog.next)
        });
        if let Some((true, _)) = feed {
            let _ = self
                .send("WATCHDOG=1")
                .inspect_err(|e| complain("WATCHDOG=1", e));
        }
        let again = self.unsent.map(|(_, at)| at);
        feed.map(|(_, next)| next).into_iter().chain(again).min()
    }

    /// Only the latest state matters, so a later one replaces what was not accepted.
    fn announce(&mut self, state: &'static str) {
        let refused = self
            .send(state)
            .inspect_err(|e| complain(state, e))
            .is_err();
        self.unsent = refused.then(|| (state, Instant::now() + TRY_AGAIN));
    }

    fn send(&self, state: &str) -> io::Result<()> {
        match &self.notify {
            Some((socket, address)) => send_to(socket, address.as_bytes(), state.as_bytes()),
            None => Ok(()),
        }
    }
}

fn complain(state: &str, error: &io::Error) {
    crate::log(&format!(
        "cannot tell the service manager {state} now: {error}"
    ));
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::linux::net::SocketAddrExt;
    use std::os::unix::net::SocketAddr;

    fn service(address: &str, more: &[(&str, &str)]) -> Service {
        let variables = [&[("NOTIFY_SOCKET", address)], more].concat();
        let find = |name: &str| variables.iter().find(|(n, _)| *n == name);
        Service::from_env(|name| find(name).map(|(_, v)| v.into())).unwrap()
    }

    fn abstract_socket(name: &str) -> UnixDatagram {
        let name = format!("{name}-{}", std::process::id());
        let address = SocketAddr::from_abstract_name(&name).unwrap();
        let socket = UnixDatagram::bind_addr(&address).unwrap();
        socket.set_nonblocking(true).unwrap();
        socket
    }

    fn next(socket: &UnixDatagram) -> Option<String> {
        let mut buf = [0; 64];
        let n = socket.recv(&mut buf).ok()?;
        Some(String::from_utf8_lossy(&buf[..n]).into())
    }

    #[test]
    fn the_watchdog_is_fed_in_time() {
        let socket = abstract_socket("nd-watchdog");
        let address = format!("@nd-watchdog-{}", std::process::id());
        let mut service = service(&address, &[("WATCHDOG_USEC", "30000000")]);
        service.ready();
        assert_eq!(next(&socket).as_deref(), Some("READY=1"));

        let now = Instant::now();
        let at = service.alive(now).unwrap();
        assert_eq!(at, now + Duration::from_secs(10));
        assert_eq!(next(&socket).as_deref(), Some("WATCHDOG=1"));
        // Other events wake the manager in between.
        assert_eq!(service.alive(now + Duration::from_secs(3)), Some(at));
        assert_eq!(next(&socket), None);
        assert!(service.alive(at).unwrap() > at);
        assert_eq!(next(&socket).as_deref(), Some("WATCHDOG=1"));
    }

    #[test]
    fn a_watchdog_for_another_process_is_not_ours() {
        let own = std::process::id().to_string();
        for (pid, fed) in [(own.as_str(), true), ("1", false)] {
            let more = [("WATCHDOG_USEC", "3000000"), ("WATCHDOG_PID", pid)];
            let mut service = service("/nowhere", &more);
            assert_eq!(service.alive(Instant::now()).is_some(), fed, "{pid}");
        }
        assert!(Service::default().alive(Instant::now()).is_none());
    }

    #[test]
    fn sockets_in_the_file_system_work() {
        let path = std::env::temp_dir().join(format!("nd-notify-{}", std::process::id()));
        let socket = UnixDatagram::bind(&path).unwrap();
        service(path.to_str().unwrap(), &[]).stopping();
        assert_eq!(next(&socket).as_deref(), Some("STOPPING=1"));
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn a_missing_or_full_socket_does_not_block() {
        service("/nowhere", &[]).ready();
        service(&"x".repeat(500), &[]).ready();
        let _socket = abstract_socket("nd-full");
        let mut full = service(&format!("@nd-full-{}", std::process::id()), &[]);
        while full.send("X=1").is_ok() {}
        full.ready();
    }

    #[test]
    fn what_a_full_queue_refused_is_repeated() {
        let socket = abstract_socket("nd-late");
        let address = format!("@nd-late-{}", std::process::id());
        // Each sender also has a limit of its own, so it takes several.
        let fill = || {
            let mut others = Vec::new();
            while others.last().is_none_or(|(sent, _)| *sent > 0) {
                let other = service(&address, &[]);
                let sent = (0..1000).take_while(|_| other.send("X=1").is_ok()).count();
                others.push((sent, other));
            }
        };
        let drain = || while next(&socket).is_some() {};

        let mut service = service(&address, &[("WATCHDOG_USEC", "30000000")]);
        fill();
        service.ready();
        let now = Instant::now();
        // Soon, not only when the watchdog is due.
        let at = service.alive(now).unwrap();
        assert!(at > now && at <= now + TRY_AGAIN);
        assert!(service.alive(at).unwrap() <= at + TRY_AGAIN);
        drain();
        let at = service.alive(at + TRY_AGAIN).unwrap();
        assert_eq!(next(&socket).as_deref(), Some("READY=1"));
        assert_eq!(next(&socket), None);
        assert_eq!(service.alive(now + TRY_AGAIN * 4), Some(at));
        assert_eq!(next(&socket), None);

        // A manager that stops before it was heard is not ready any more.
        fill();
        service.ready();
        service.stopping();
        drain();
        service.alive(Instant::now() + TRY_AGAIN);
        assert_eq!(next(&socket).as_deref(), Some("STOPPING=1"));
        assert_eq!(next(&socket), None);
    }
}
