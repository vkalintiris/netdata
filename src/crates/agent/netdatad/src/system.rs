// SPDX-License-Identifier: GPL-3.0-or-later
//! Whether the machine is going down, which the status file tells apart from a stop of the daemon alone. C is told over
//! D-Bus by `logind`; systemd says the same to `systemctl`.

use std::time::Duration;

use nd_process::{Command, Limits, Spawner, Stderr};

/// A SIGTERM waits no longer than this before the shutdown begins.
const PATIENCE: Duration = Duration::from_secs(2);

/// `false` also where it cannot be known: no systemd, or nothing that answers.
pub async fn is_stopping(spawner: &Spawner) -> bool {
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
