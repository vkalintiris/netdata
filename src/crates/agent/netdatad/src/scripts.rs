// SPDX-License-Identifier: GPL-3.0-or-later
//! The scripts among the stock plugins that answer a question of the daemon.

use std::path::{Path, PathBuf};
use std::time::Duration;

use nd_process::{Command, Limits, Spawner, Stderr};
use nd_system_info::SCRIPT_OUTPUT_MAX;

use crate::environment::Variables;

#[derive(Clone)]
pub struct Scripts {
    pub spawner: Spawner,
    /// The first directory of plugins.
    pub directory: PathBuf,
    pub variables: Variables,
}

impl Scripts {
    pub fn path(&self, name: &str) -> PathBuf {
        self.directory.join(name)
    }

    /// The output of a script that succeeded. Everything else is logged.
    pub async fn ask(
        &self,
        name: &'static str,
        argument: Option<&str>,
        timeout: Duration,
    ) -> Option<Vec<u8>> {
        let script: &Path = &self.path(name);
        let mut command = match nd_process::interpreter_of(script) {
            Some(shell) => {
                let mut command = Command::new(shell);
                command.arg(script);
                command
            }
            None => Command::new(script),
        };
        command
            .envs(self.variables.iter().cloned())
            .stderr(Stderr::Log(name.into()));
        if let Some(argument) = argument {
            command.arg(argument);
        }
        let limits = Limits {
            timeout,
            max_output: SCRIPT_OUTPUT_MAX,
        };
        match self.spawner.run(command, limits).await {
            Ok(output) if output.ended.success() => return Some(output.stdout),
            Ok(output) => tracing::error!("{name} exited abnormally: {}", output.ended),
            Err(e) => tracing::error!("cannot run '{}': {e}", script.display()),
        }
        None
    }
}
