// SPDX-License-Identifier: GPL-3.0-or-later
//! The two programs that discovery asks: `cgroup-name` and `cgroup-network`.

use std::{
    path::Path,
    process::Command,
    time::{Duration, Instant},
};

use super::config::NAME_TIMEOUT_VARIABLE;
use crate::{Env, Helper, Line, Stop};

/// What the helper of names gets after the timeout of the user, and then again to exit.
const GRACE: Duration = Duration::from_secs(2);
/// The longest record of a name.
const RECORD_MAX: usize = 8190;

/// What the helpers need to know.
pub(super) struct Context<'a> {
    pub env: &'a Env,
    pub stop: &'a Stop,
    /// `cgroup-name timeout`; None waits for ever.
    pub timeout: Option<Duration>,
}

impl Context<'_> {
    fn command(&self, script: &Path) -> Command {
        let timeout = self.timeout.map_or(0, |time| time.as_millis());
        let mut command = self.env.command(script);
        command
            .env(NAME_TIMEOUT_VARIABLE, timeout.to_string())
            .env("NETDATA_HOST_PREFIX", &self.env.setup.host_prefix);
        command
    }
    fn deadline(&self) -> Option<Instant> {
        self.timeout.map(|time| Instant::now() + time + GRACE)
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum NameAnswer {
    /// It ended with a code, after this record or none.
    Exited(Option<i32>, Option<String>),
    /// It did not answer, or did not end: it was killed, and is not to be asked again.
    Hung,
    CannotRun(String),
    Stopped,
}

/// Runs `cgroup-name <id> <intermediate id>`.
pub(super) fn name(cx: &Context<'_>, script: &Path, id: &str, intermediate: &str) -> NameAnswer {
    let mut command = cx.command(script);
    command.arg(id).arg(intermediate);
    let mut helper = match Helper::spawn(command, cx.stop) {
        Ok(helper) => helper,
        Err(error) => return NameAnswer::CannotRun(error.to_string()),
    };
    let record = match helper.line(cx.deadline()) {
        Ok(Line::Is(line)) => (line.len() <= RECORD_MAX).then(|| line.to_owned()),
        Ok(Line::End) => None,
        Ok(Line::Stopped) => return NameAnswer::Stopped,
        Ok(Line::TimedOut) | Err(_) => return NameAnswer::Hung,
    };
    match helper.finish(GRACE) {
        Ok(Some(status)) => NameAnswer::Exited(status.code(), record),
        _ if cx.stop.is_set() => NameAnswer::Stopped,
        _ => NameAnswer::Hung,
    }
}

/// Runs `cgroup-network --cgroup <directory>`: the interfaces of the host and their names inside the cgroup.
pub(super) fn network(cx: &Context<'_>, script: &Path, directory: &Path) -> Vec<(String, String)> {
    let mut command = cx.command(script);
    command.arg("--cgroup").arg(directory);
    let mut interfaces = Vec::new();
    let mut helper = match Helper::spawn(command, cx.stop) {
        Ok(helper) => helper,
        Err(error) => {
            tracing::error!("cannot run '{}': {error}", script.display());
            return interfaces;
        }
    };
    // for all lines, so that it cannot hold discovery for ever
    let deadline = cx.deadline();
    loop {
        match helper.line(deadline) {
            Ok(Line::Is(line)) => {
                let line = line.trim();
                if line.is_empty() {
                    continue;
                }
                match line.split_once(' ') {
                    Some((host, guest)) => interfaces.push((host.to_owned(), guest.to_owned())),
                    None => tracing::error!("no name inside the container after '{line}'"),
                }
            }
            Ok(Line::End) => break,
            Ok(Line::Stopped) => return interfaces,
            Ok(Line::TimedOut) | Err(_) => {
                tracing::error!("'{}' did not end; killing it", script.display());
                return interfaces;
            }
        }
    }
    let _ = helper.finish(GRACE);
    interfaces
}
