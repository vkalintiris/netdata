// SPDX-License-Identifier: GPL-3.0-or-later

//! The Agent of a static installation, as a child of the service. It runs until its state is copied.
//!
//! With systemd, a unit does this. The service does it on systems without one, and if that unit could not be kept.

use super::progress::Progress;
use super::{STATIC, trees::static_agents};
use crate::installation::Installation;
use crate::log;
use crate::status::Updater;
use crate::sys::check;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const OPTIONS: [&str; 3] = ["-P", "/run/netdata/netdata.pid", "-D"];

#[derive(Default)]
pub struct Earlier {
    process: Option<Updater>,
    /// Not before, because the last one ended soon.
    start_at: Option<Instant>,
}

impl Earlier {
    /// Starts it if it does not run and may. Returns when to call this again.
    pub fn tend(&mut self, installation: &Installation, now: Instant) -> Instant {
        let timing = &installation.package.timing;
        let later = now + timing.look;
        if self.process.as_ref().is_some_and(Updater::runs) {
            return later;
        }
        if let Some(at) = self.start_at.filter(|at| now < *at) {
            return at;
        }
        // The second is for one that somebody else started.
        if Progress::is_moving(&installation.places) || !static_agents().is_empty() {
            return later;
        }
        self.start_at = Some(now + timing.pause);
        match start() {
            Ok(process) => {
                log("starting the Agent of the static installation");
                self.process = process;
            }
            Err(e) => log(&format!(
                "cannot start the Agent of the static installation: {e}"
            )),
        }
        now + timing.pause
    }

    pub fn stop(&mut self, patience: Duration) {
        let Some(process) = self.process.take() else {
            return;
        };
        let pid = process.pid as libc::pid_t;
        let start = Instant::now();
        let wait = |until: Duration| {
            while process.runs() && start.elapsed() < until {
                std::thread::sleep(Duration::from_millis(20));
            }
        };
        // Only this thread collects children, so the pid is still that of the Agent.
        // SAFETY: kill() has no memory effects.
        let send = |signal| _ = unsafe { libc::kill(pid, signal) };
        // It counts signals, and gives up on a clean end after some. So there is only one.
        send(libc::SIGTERM);
        wait(patience);
        if process.runs() {
            send(libc::SIGKILL);
            wait(patience * 2);
        }
    }
}

/// It dies with the service, because the next one starts another.
fn start() -> std::io::Result<Option<Updater>> {
    let parent = std::process::id() as libc::pid_t;
    let mut command = Command::new(Path::new(STATIC).join("bin/netdata"));
    command.args(OPTIONS).stdin(Stdio::null());
    // SAFETY: these may be called between fork and exec, and the set is initialised before use.
    unsafe {
        command.pre_exec(move || {
            // The service reads its signals from a descriptor.
            let mut none = std::mem::zeroed();
            libc::sigemptyset(&mut none);
            let null = std::ptr::null_mut();
            check(libc::sigprocmask(libc::SIG_SETMASK, &none, null))?;
            check(libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM, 0, 0, 0))?;
            // It may have died before.
            if libc::getppid() != parent {
                return Err(std::io::ErrorKind::NotFound.into());
            }
            Ok(())
        });
    }
    Ok(Updater::of(command.spawn()?.id()))
}
