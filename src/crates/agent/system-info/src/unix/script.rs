// SPDX-License-Identifier: GPL-3.0-or-later
//! Running `system-info.sh`.

use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

use nix::sys::signal::{Signal, killpg};
use nix::unistd::Pid;
use tokio::io::AsyncReadExt;
use tokio::process::Command;

use crate::info::SystemInfo;
use crate::script::{SCRIPT_OUTPUT_MAX, SCRIPT_TIMEOUT, ScriptError, StartupAnswer};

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

impl SystemInfo {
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

#[cfg(test)]
mod tests;
