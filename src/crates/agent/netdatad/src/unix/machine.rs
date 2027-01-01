// SPDX-License-Identifier: GPL-3.0-or-later
//! Scripts and programs of the system that say what the machine is, and whether it goes down.

use std::path::Path;
use std::time::Duration;

use nd_process::{Command, Limits, Spawner, Stderr};
use nd_status_file::ExitReason;
use nd_system_info::{RuntimeDetection, SCRIPT_OUTPUT_MAX, SCRIPT_TIMEOUT, SystemInfo};

use crate::environment::Variables;
use crate::scripts::Scripts;

/// A SIGTERM waits no longer than this before the shutdown begins.
const PATIENCE: Duration = Duration::from_secs(2);

/// Runs `system-info.sh` of the directory `plugins`, which finds what the machine is. Without it the agent works, and knows
/// less. The second value is for the variables of children.
pub async fn startup_facts(
    spawner: &Spawner,
    plugins: &Path,
    variables: &Variables,
) -> (SystemInfo, Vec<(String, String)>) {
    let script = plugins.join("system-info.sh");
    let mut info = SystemInfo::default();
    let mut command = Command::new(&script);
    command
        .arg("--bounded")
        .envs(variables.iter().cloned())
        .stderr(Stderr::Log("system-info.sh".into()));
    let limits = Limits {
        timeout: SCRIPT_TIMEOUT,
        max_output: SCRIPT_OUTPUT_MAX,
    };
    let answer = match spawner.run(command, limits).await {
        Ok(output) => info.apply_startup(&output.stdout),
        Err(e) => {
            tracing::error!("SYSTEM INFO: cannot run '{}': {e:?}", script.display());
            Default::default()
        }
    };
    if answer.discarded > 0 {
        tracing::warn!(
            "SYSTEM INFO: {} of its lines were not understood",
            answer.discarded
        );
    }
    (info, answer.applied)
}

/// What can change while the machine runs. What is wrong is logged.
pub async fn runtime_facts(scripts: &Scripts) -> Option<RuntimeDetection> {
    let output = scripts
        .ask("system-info.sh", Some("--runtime"), SCRIPT_TIMEOUT)
        .await?;
    let found = RuntimeDetection::parse(&output);
    if found.is_none() {
        tracing::error!("SYSTEM INFO: the answer of system-info.sh is not complete");
    }
    found
}

/// Whether the machine is going down after a request to stop, which the status file tells apart from a stop of the daemon
/// alone. C is told over D-Bus by `logind`; systemd says the same to `systemctl`. `false` also where it cannot be known: no
/// systemd, or nothing that answers.
pub async fn is_stopping(spawner: &Spawner, request: ExitReason) -> bool {
    if !nd_sys::HAS_SYSTEMD || request != ExitReason::SIGTERM {
        return false;
    }
    let mut command = Command::new("systemctl");
    command.arg("is-system-running").stderr(Stderr::Null);
    let limits = Limits {
        timeout: PATIENCE,
        max_output: 64,
    };
    // the exit code is a failure for every state but `running`
    let answer = spawner.run(command, limits).await;
    answer.is_ok_and(|output| output.stdout.trim_ascii() == b"stopping")
}
