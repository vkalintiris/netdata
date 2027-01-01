// SPDX-License-Identifier: GPL-3.0-or-later
//! Finds the Bash of [`crate::bash`] on this machine, and says once when there is none.

use std::borrow::Cow;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use nd_sys::unix::{Pinned, open_directory_of_root};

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
            let bash = if as_root { of_root_alone(&bash)? } else { bash };
            is_new_enough(&bash).then_some(bash)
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

/// The path without links of a program that only root can change. Root runs nothing else, and it runs this path: a link
/// on the way can be of another user, who could change it after the check.
fn of_root_alone(program: &Path) -> Option<PathBuf> {
    let real = program.canonicalize().ok()?;
    let directory = open_directory_of_root(real.parent()?)?;
    let (file, status) = Pinned::at(&directory, real.file_name()?).ok()?;
    let only_root = status.st_uid == 0 && status.st_mode & 0o022 == 0 && !file.has_hidden_rights();
    only_root.then_some(real)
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
    use std::fs::Permissions;
    use std::os::unix::fs::PermissionsExt as _;

    use super::*;

    #[test]
    fn the_bash_of_apple_is_too_old() {
        assert!(!is_new_enough(Path::new("/bin/bash")));
        assert!(!is_new_enough(Path::new("/nonexistent/bash")));
    }

    #[test]
    fn root_gets_the_program_behind_a_link() {
        let directory = tempfile::tempdir().unwrap();
        let link = directory.path().join("bash");
        std::os::unix::fs::symlink("/bin/bash", &link).unwrap();
        let real = Path::new("/bin/bash").canonicalize().unwrap();
        assert_eq!(of_root_alone(&link), Some(real));
    }

    #[test]
    fn root_takes_no_program_that_others_can_change() {
        let directory = tempfile::tempdir().unwrap();
        // as root the file is of root, and the mode of the directory decides
        std::fs::set_permissions(directory.path(), Permissions::from_mode(0o777)).unwrap();
        let program = directory.path().join("bash");
        std::fs::write(&program, "").unwrap();
        assert_eq!(of_root_alone(&program), None);
    }
}
