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
}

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
        })
    }

    pub fn ready(&self) {
        self.send("READY=1");
    }

    pub fn stopping(&self) {
        self.send("STOPPING=1");
    }

    /// Feeds the watchdog when it is time to. Returns when to call it next.
    pub fn alive(&mut self, now: Instant) -> Option<Instant> {
        let watchdog = self.watchdog.as_mut()?;
        let due = watchdog.next <= now;
        if due {
            watchdog.next = now + watchdog.every;
        }
        let next = watchdog.next;
        if due {
            self.send("WATCHDOG=1");
        }
        Some(next)
    }

    fn send(&self, state: &str) {
        let Some((socket, address)) = &self.notify else {
            return;
        };
        if let Err(e) = send_to(socket, address.as_bytes(), state.as_bytes()) {
            crate::log(&format!("cannot tell the service manager {state}: {e}"));
        }
    }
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
        let full = service(&format!("@nd-full-{}", std::process::id()), &[]);
        (0..600).for_each(|_| full.ready());
    }
}
