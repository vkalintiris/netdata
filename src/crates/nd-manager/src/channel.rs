// SPDX-License-Identifier: GPL-3.0-or-later

//! Serves the channel of one program: a thread that starts what the program asks for and reports on it.
//!
//! The descriptors in a request can be anything the caller can open, and closing one can block for as long as the
//! caller likes: a TCP socket that lingers, or a file on a FUSE mount of its own. So each caller has a thread, and each
//! thread its own descriptor table. A caller can block only the thread that serves it, and no other caller's programs
//! inherit its descriptors. The main thread needs none of these threads to stop programs.

use crate::proto::{MAX_REQUEST, REQUEST_FDS, Request, Status};
use crate::registry::{ChannelSlot, Id, Inbox, Shared, WAKE_SIGNAL};
use crate::spawn::{Progress, progress};
use crate::start::{Caller, start};
use crate::sys::{check, descriptor_limit, is_unix_stream, recv_packet, send_now};
use std::collections::BTreeMap;
use std::io;
use std::os::fd::{AsFd, AsRawFd, FromRawFd, IntoRawFd, OwnedFd, RawFd};
use std::sync::{Arc, Once, mpsc};
use std::thread;
use std::time::Instant;

/// Reasons repeat names from the request. A long one would not fit in the socket.
const MAX_REASON: usize = 1000;

struct Channel {
    shared: Arc<Shared>,
    /// The program at the other end.
    id: Id,
    program: String,
    inbox: Arc<Inbox>,
    socket: Option<OwnedFd>,
    started: BTreeMap<Id, Started>,
}

struct Started {
    pid: libc::pid_t,
    status: OwnedFd,
    /// Until it is known whether the program runs.
    report: Option<OwnedFd>,
    refused: bool,
    stopping: bool,
    kill_at: Option<Instant>,
}

/// Starts the thread that serves `socket` until program `id` and everything it started are gone.
pub fn serve(
    shared: &Arc<Shared>,
    id: Id,
    program: &str,
    inbox: Arc<Inbox>,
    socket: OwnedFd,
    slot: ChannelSlot,
) -> io::Result<()> {
    let number = socket.as_raw_fd();
    let (shared, program) = (shared.clone(), program.to_string());
    let (sender, receiver) = mpsc::channel();
    thread::Builder::new()
        .name("channel".into())
        .stack_size(512 * 1024)
        .spawn(move || {
            let _slot = slot;
            let private = own_descriptor_table();
            let _ = sender.send(private);
            // SAFETY: serve() gives up its descriptor when the table is shared, and otherwise this is a copy.
            let socket = unsafe { OwnedFd::from_raw_fd(number) };
            if private {
                close_all_but(number);
            }
            inbox.attach();
            Channel {
                shared,
                id,
                program,
                inbox,
                socket: Some(socket),
                started: BTreeMap::new(),
            }
            .run();
        })?;
    if receiver.recv() != Ok(true) {
        let _ = socket.into_raw_fd();
        static LOGGED: Once = Once::new();
        LOGGED.call_once(|| {
            crate::log(
                "cannot separate the descriptors of callers: one can delay the programs of another",
            );
        });
    }
    Ok(())
}

impl Channel {
    fn run(mut self) {
        let mut buf = vec![0; MAX_REQUEST];
        loop {
            let news = self.inbox.take();
            for (id, wait_status) in news.exits {
                self.exited(id, wait_status);
            }
            if news.closed {
                self.socket = None;
                if self.started.is_empty() {
                    return;
                }
            }
            self.expire();
            let ready = match self.wait() {
                Ok(ready) => ready,
                // Without a way to wait, a busy loop would be the only alternative.
                Err(e) => {
                    crate::log(&format!("stopped serving '{}': {e}", self.program));
                    return;
                }
            };
            for (id, event) in ready.started {
                match event {
                    Event::Report => self.check_start(id),
                    Event::Hangup => self.stop(id),
                }
            }
            if ready.request {
                self.serve_request(&mut buf);
            }
        }
    }

    /// Waits for a request, for something about a started program, for a deadline or for news.
    fn wait(&self) -> io::Result<Ready> {
        let mut fds = Vec::new();
        let mut events = Vec::new();
        let mut watch = |fd: &OwnedFd, flags, event| {
            fds.push(libc::pollfd {
                fd: fd.as_raw_fd(),
                events: flags,
                revents: 0,
            });
            events.push(event);
        };
        if let Some(socket) = &self.socket {
            watch(socket, libc::POLLIN, None);
        }
        for (id, started) in &self.started {
            if let Some(report) = &started.report {
                watch(report, libc::POLLIN, Some((*id, Event::Report)));
            }
            if !started.stopping {
                let flags = libc::POLLIN | libc::POLLRDHUP;
                watch(&started.status, flags, Some((*id, Event::Hangup)));
            }
        }
        let deadline = self.started.values().filter_map(|s| s.kill_at).min();
        let mut ready = Ready::default();
        match poll_or_wake(&mut fds, deadline) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::Interrupted => return Ok(ready),
            Err(e) => return Err(e),
        }
        for (_, event) in fds.iter().zip(events).filter(|(fd, _)| fd.revents != 0) {
            match event {
                None => ready.request = true,
                Some(event) => ready.started.push(event),
            }
        }
        Ok(ready)
    }

    fn serve_request(&mut self, buf: &mut [u8]) {
        let Some(socket) = &self.socket else {
            return;
        };
        let packet = match recv_packet(socket.as_fd(), buf) {
            Ok(packet) if packet.len > 0 || !packet.fds.is_empty() => packet,
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => return,
            _ => {
                self.socket = None;
                return;
            }
        };
        let mut fds = packet.fds;
        // Without a status socket there is nowhere to report to; dropping the descriptors tells the caller.
        if fds.len() < REQUEST_FDS || !is_unix_stream(fds[REQUEST_FDS - 1].as_fd()) {
            return;
        }
        let status = fds.remove(REQUEST_FDS - 1);
        let caller = Caller {
            id: self.id,
            program: &self.program,
            inbox: &self.inbox,
        };
        let result = if packet.truncated {
            Err("the request is too large".to_string())
        } else {
            serde_json::from_slice::<Request>(&buf[..packet.len])
                .map_err(|e| format!("malformed request: {e}"))
                .and_then(|request| start(&self.shared, &request, &fds, Some(&caller)))
        };
        match result {
            Ok((id, spawned)) => {
                let started = Started {
                    pid: spawned.pid,
                    status,
                    report: Some(spawned.report),
                    refused: false,
                    stopping: false,
                    kill_at: None,
                };
                self.started.insert(id, started);
            }
            Err(reason) => refuse(&status, reason),
        }
    }

    fn check_start(&mut self, id: Id) {
        if let Some(started) = self.started.get_mut(&id) {
            started.check();
        }
    }

    fn stop(&mut self, id: Id) {
        if let Some(started) = self.started.get_mut(&id) {
            started.stopping = true;
            started.kill_at = self.shared.registry().stop(id);
        }
    }

    fn expire(&mut self) {
        let now = Instant::now();
        let mut expired = false;
        for started in self.started.values_mut() {
            if started.kill_at.is_some_and(|at| at <= now) {
                started.kill_at = None;
                expired = true;
            }
        }
        if expired {
            self.shared.registry().expire(now);
        }
    }

    fn exited(&mut self, id: Id, wait_status: i32) {
        let Some(mut started) = self.started.remove(&id) else {
            return;
        };
        started.check();
        if !started.refused {
            report(&started.status, &Status::Exited { wait_status });
        }
    }
}

impl Started {
    /// Tells the caller how the start went, once that is known.
    fn check(&mut self) {
        let Some(pipe) = &self.report else {
            return;
        };
        match progress(pipe.as_fd()) {
            Progress::Starting => return,
            Progress::Running => report(&self.status, &Status::Started { pid: self.pid }),
            Progress::Failed(reason) => {
                self.refused = true;
                refuse(&self.status, format!("cannot start: {reason}"));
            }
        }
        self.report = None;
    }
}

#[derive(Default)]
struct Ready {
    request: bool,
    started: Vec<(Id, Event)>,
}

enum Event {
    Report,
    Hangup,
}

fn refuse(socket: &OwnedFd, mut reason: String) {
    if reason.len() > MAX_REASON {
        reason.truncate(reason.floor_char_boundary(MAX_REASON));
        reason.push_str("...");
    }
    report(socket, &Status::Refused { reason });
}

/// A caller that does not read its status loses it. The connection ends then, since half a line would hide what
/// follows; for a running program that counts as a request to stop it.
fn report(socket: &OwnedFd, status: &Status) {
    let mut line = serde_json::to_vec(status).expect("a status is always valid JSON");
    line.push(b'\n');
    if !send_now(socket.as_fd(), &line).is_ok_and(|n| n == line.len()) {
        // SAFETY: shutdown() has no memory effects.
        unsafe { libc::shutdown(socket.as_raw_fd(), libc::SHUT_RDWR) };
    }
}

/// Returns [`io::ErrorKind::Interrupted`] when woken through the inbox.
fn poll_or_wake(fds: &mut [libc::pollfd], deadline: Option<Instant>) -> io::Result<()> {
    let timeout = deadline.map(|at| {
        let left = at.saturating_duration_since(Instant::now());
        // SAFETY: timespec is plain data. Its other fields differ between platforms.
        let mut timeout: libc::timespec = unsafe { std::mem::zeroed() };
        timeout.tv_sec = left.as_secs() as _;
        timeout.tv_nsec = left.subsec_nanos() as _;
        timeout
    });
    // SAFETY: the mask is initialised by the kernel's answer before it is changed, and every pointer outlives the call.
    unsafe {
        let mut mask = std::mem::zeroed();
        libc::pthread_sigmask(libc::SIG_SETMASK, std::ptr::null(), &mut mask);
        libc::sigdelset(&mut mask, WAKE_SIGNAL);
        let timeout = timeout.as_ref().map_or(std::ptr::null(), |t| t as *const _);
        check(libc::ppoll(
            fds.as_mut_ptr(),
            fds.len() as _,
            timeout,
            &mask,
        ))?;
    }
    Ok(())
}

/// Gives the calling thread a copy of the descriptor table. Returns whether it worked.
fn own_descriptor_table() -> bool {
    // Container runtimes allow close_range() (Linux 5.9) but often not unshare(). No descriptor has this number.
    let none = libc::c_uint::MAX;
    // SAFETY: Rust objects own descriptors by number, and serve() makes sure that each number has one owner.
    unsafe {
        libc::syscall(
            libc::SYS_close_range,
            none,
            none,
            libc::CLOSE_RANGE_UNSHARE as libc::c_uint,
        ) == 0
            || libc::unshare(libc::CLONE_FILES) == 0
    }
}

/// Closes this table's copies of what the other threads have open. Kept open here, they would hide that the other
/// thread closed them.
fn close_all_but(keep: RawFd) {
    let close_range = |first: RawFd, last: libc::c_uint| {
        // SAFETY: the table is private to this thread, which owns nothing but `keep`.
        first as libc::c_uint > last
            || unsafe { libc::syscall(libc::SYS_close_range, first, last, 0 as libc::c_uint) } == 0
    };
    if close_range(3, keep as libc::c_uint - 1) && close_range(keep + 1, libc::c_uint::MAX) {
        return;
    }
    for fd in (3..descriptor_limit()).filter(|fd| *fd != keep) {
        // SAFETY: as above.
        unsafe { libc::close(fd) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;
    use std::os::unix::net::UnixStream;

    #[test]
    fn long_reasons_are_cut_between_characters() {
        let (ours, mut theirs) = UnixStream::pair().unwrap();
        refuse(&ours.into(), "é".repeat(100_000) + "x");
        let mut line = String::new();
        theirs.read_to_string(&mut line).unwrap();
        assert!(line.len() < 1100 && line.ends_with("...\"}}\n"), "{line}");
    }

    #[test]
    fn a_status_that_does_not_fit_ends_the_connection() {
        let (ours, mut theirs) = UnixStream::pair().unwrap();
        let ours = OwnedFd::from(ours);
        while send_now(ours.as_fd(), b"x").is_ok() {}
        report(&ours, &Status::Exited { wait_status: 0 });
        // Ends although `ours` is still open.
        theirs.read_to_end(&mut Vec::new()).unwrap();
        drop(ours);
    }
}
