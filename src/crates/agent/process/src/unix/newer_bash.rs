// SPDX-License-Identifier: GPL-3.0-or-later
//! Finds the Bash of [`crate::bash`] on this machine, and says once when there is none.

use std::borrow::Cow;
use std::os::unix::fs::MetadataExt as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use crate::bash;

/// A `bash` that does not answer holds up the daemon this long at most.
const PATIENCE: Duration = Duration::from_secs(5);

/// The newer Bash, if there is one. Looked for at the first question, which the daemon asks after it became its own user.
fn bash() -> Option<&'static Path> {
    static FOUND: OnceLock<Option<PathBuf>> = OnceLock::new();
    let found = FOUND.get_or_init(|| {
        let path = std::env::var_os("PATH").unwrap_or_default();
        let as_root = nix::unistd::geteuid().is_root();
        let found = bash::find(&path, |bash| {
            (!as_root || is_of_root_alone(bash)) && is_new_enough(bash)
        });
        match &found {
            Some(bash) => tracing::info!("alarm-notify.sh runs with {}", bash.display()),
            None if as_root => tracing::warn!(
                "HEALTH: alarm-notify.sh sends no alert notifications: it needs Bash 4 or later (macOS has 3.2), and an \
                 Agent that runs as root takes only one that nobody but root can change, which that of Homebrew is not. \
                 Install one, for example with 'port install bash', and restart the Agent."
            ),
            None => tracing::warn!(
                "HEALTH: alarm-notify.sh sends no alert notifications: it needs Bash 4 or later, and none was found \
                 (macOS has 3.2). Install one, for example with 'brew install bash', and restart the Agent."
            ),
        }
        found
    });
    found.as_deref()
}

/// Root runs nothing that another user could change.
fn is_of_root_alone(program: &Path) -> bool {
    std::fs::canonicalize(program).is_ok_and(|real| {
        real.ancestors().all(|part| {
            std::fs::metadata(part).is_ok_and(|meta| meta.uid() == 0 && meta.mode() & 0o022 == 0)
        })
    })
}

/// Runs `program` to see whether it is Bash 4 or later.
fn is_new_enough(program: &Path) -> bool {
    if !program.is_file() {
        return false;
    }
    let mut command = Command::new(program);
    command
        .args(["-c", "[ \"${BASH_VERSINFO[0]:-0}\" -ge 4 ]"])
        .env_clear()
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let Ok(mut child) = command.spawn() else {
        return false;
    };
    let end = Instant::now() + PATIENCE;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return status.success(),
            Ok(None) if Instant::now() < end => std::thread::sleep(Duration::from_millis(5)),
            _ => {
                // it may have just ended: then there is nothing to kill
                let _ = child.kill();
                let _ = child.wait();
                return false;
            }
        }
    }
}

/// Whether a script or program can be started here: `alarm-notify.sh` only with a newer Bash.
pub fn can_start(path: &Path) -> bool {
    !bash::is_needed(path) || bash().is_some()
}

/// The shell that a script needs instead of the one of its first line.
pub fn interpreter_of(script: &Path) -> Option<&'static Path> {
    bash::is_needed(script).then(bash).flatten()
}

/// A line of [`crate::Command::shell`] with that shell.
pub(crate) fn with_interpreter(line: &[u8]) -> Cow<'_, [u8]> {
    // the script of another name does not make the daemon look for a Bash
    if bash::line_with(line, Path::new("bash")).is_none() {
        return line.into();
    }
    let with = bash().and_then(|bash| bash::line_with(line, bash));
    with.map_or_else(|| line.into(), Cow::Owned)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_bash_of_apple_is_too_old() {
        assert!(!is_new_enough(Path::new("/bin/bash")));
        assert!(!is_new_enough(Path::new("/nonexistent/bash")));
        assert!(is_of_root_alone(Path::new("/bin/bash")));
    }
}
