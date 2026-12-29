// SPDX-License-Identifier: GPL-3.0-or-later
//! Running `system-info.sh` and reading its two answers: `name=value` lines at startup, and the framed protocol of
//! `--runtime` while the daemon runs.

use std::path::Path;
use std::process::{ExitStatus, Stdio};
use std::time::Duration;

use nix::sys::signal::{Signal, killpg};
use nix::unistd::Pid;
use tokio::io::AsyncReadExt;
use tokio::process::Command;

use crate::info::{SystemField, SystemInfo};
use crate::runtime::RuntimeDetection;

/// How long the script may run.
pub const SCRIPT_TIMEOUT: Duration = Duration::from_secs(30);
/// The output must be shorter than this.
pub const SCRIPT_OUTPUT_MAX: usize = 64 * 1024;

#[derive(Debug)]
pub enum ScriptError {
    Spawn(std::io::Error),
    Io(std::io::Error),
    Deadline,
    TooLong,
    Nul,
    Failed(ExitStatus),
    /// A runtime answer that is not one whole, well formed response.
    Malformed,
    /// A startup answer without a single known value.
    NothingApplied,
}

impl std::fmt::Display for ScriptError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Spawn(e) => write!(f, "unable to spawn script: {e}"),
            Self::Io(e) => write!(f, "reading script output failed: {e}"),
            Self::Deadline => f.write_str("execution deadline exceeded"),
            Self::TooLong => f.write_str("script output reached the 64 KiB limit"),
            Self::Nul => f.write_str("script output contains a NUL byte"),
            Self::Failed(status) => write!(f, "script exited unsuccessfully ({status})"),
            Self::Malformed => f.write_str("malformed or incomplete runtime response"),
            Self::NothingApplied => f.write_str("the startup response has no known value"),
        }
    }
}

impl std::error::Error for ScriptError {}

/// The process group of the script. Dropping it, which is how a caller cancels, kills what is left of it.
struct Group(Option<Pid>);

impl Group {
    fn kill(&mut self) {
        if let Some(pid) = self.0.take() {
            // the group may be gone already, which is what is wanted
            let _ = killpg(pid, Signal::SIGKILL);
        }
    }
}

impl Drop for Group {
    fn drop(&mut self) {
        self.kill();
    }
}

/// Runs a command in its own process group and returns its output, if it ends well and within the limits.
async fn run(mut command: Command, timeout: Duration) -> Result<Vec<u8>, ScriptError> {
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .process_group(0)
        .spawn()
        .map_err(ScriptError::Spawn)?;
    let mut group = Group(
        child
            .id()
            .and_then(|id| i32::try_from(id).ok())
            .map(Pid::from_raw),
    );
    let stdout = child.stdout.take();

    let mut output = Vec::new();
    let read = async {
        if let Some(stdout) = stdout {
            let mut limited = stdout.take(SCRIPT_OUTPUT_MAX as u64);
            limited
                .read_to_end(&mut output)
                .await
                .map_err(ScriptError::Io)?;
        }
        if output.len() >= SCRIPT_OUTPUT_MAX {
            return Err(ScriptError::TooLong);
        }
        Ok(())
    };
    let exit = async {
        let status = child.wait().await.map_err(ScriptError::Io)?;
        // whatever the script left behind would hold the pipe open
        group.kill();
        Ok(status)
    };
    let ((), status) = tokio::time::timeout(timeout, async { tokio::try_join!(read, exit) })
        .await
        .map_err(|_| ScriptError::Deadline)??;

    if output.contains(&0) {
        return Err(ScriptError::Nul);
    }
    if !status.success() {
        return Err(ScriptError::Failed(status));
    }
    Ok(output)
}

async fn run_script(script: &Path, mode: &str) -> Result<Vec<u8>, ScriptError> {
    let mut command = Command::new(script);
    command.arg(mode);
    run(command, SCRIPT_TIMEOUT).await
}

/// What a startup answer did.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct StartupAnswer {
    /// The known names and their values, which the daemon exports to the environment of its plugins and scripts.
    pub applied: Vec<(String, String)>,
    /// Malformed lines and unknown names.
    pub discarded: usize,
}

impl SystemInfo {
    /// Takes the `name=value` lines of a startup answer (`system_info_parse_startup()`).
    pub fn apply_startup(&mut self, output: &[u8]) -> StartupAnswer {
        let mut answer = StartupAnswer::default();
        for line in output.split(|&c| c == b'\n') {
            let mut parts = line.splitn(2, |&c| c == b'=');
            let (name, Some(value)) = (parts.next().unwrap_or_default(), parts.next()) else {
                answer.discarded += usize::from(!line.is_empty());
                continue;
            };
            let value = value.split(|&c| c == b'\r').next().unwrap_or_default();
            if name.is_empty() {
                answer.discarded += 1;
                continue;
            }
            // optional fields are legitimately empty
            if value.is_empty() {
                continue;
            }
            let name = String::from_utf8_lossy(name);
            if self.set_by_name(&name, value) {
                let value = String::from_utf8_lossy(value).into_owned();
                answer.applied.push((name.into_owned(), value));
            } else {
                answer.discarded += 1;
            }
        }

        // a route without a usable interface is the same absence a runtime detection reports
        if self.get(SystemField::NetworkDefaultIface) == Some("unknown")
            && self.get(SystemField::NetworkDefaultIfaceIp) == Some("unknown")
        {
            self.set(SystemField::NetworkDefaultIface, None);
            self.set(SystemField::NetworkDefaultIfaceIp, None);
            self.set(SystemField::NetworkDefaultIfaceDetection, None);
        }
        answer
    }

    /// `rrdhost_system_info_detect()` without the hardware, see [`SystemInfo::set_hardware`].
    pub async fn detect(&mut self, script: &Path) -> Result<StartupAnswer, ScriptError> {
        let output = run_script(script, "--bounded").await?;
        let answer = self.apply_startup(&output);
        if answer.applied.is_empty() || answer.discarded != 0 {
            tracing::warn!(
                "SYSTEM INFO: startup response applied {} values and discarded {} malformed or unknown records",
                answer.applied.len(),
                answer.discarded
            );
        }
        if answer.applied.is_empty() {
            return Err(ScriptError::NothingApplied);
        }
        Ok(answer)
    }
}

impl RuntimeDetection {
    /// Runs the script with `--runtime`. Drop the future to cancel.
    pub async fn detect(script: &Path) -> Result<Self, ScriptError> {
        let output = run_script(script, "--runtime").await?;
        Self::parse(&output).ok_or(ScriptError::Malformed)
    }
}

#[cfg(test)]
mod tests;
