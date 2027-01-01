// SPDX-License-Identifier: GPL-3.0-or-later
//! What the machine is. Windows is asked; the scripts of the other systems do not run here.

use std::path::Path;

use nd_process::Spawner;
use nd_status_file::{DiskSpace, ExitReason};
use nd_system_info::{RuntimeDetection, SystemInfo};

use crate::environment::Variables;
use crate::scripts::Scripts;

/// The second value is for the variables of children.
pub async fn startup_facts(
    _: &Spawner,
    plugins: &Path,
    _: &Variables,
) -> (SystemInfo, Vec<(String, String)>) {
    let mut info = SystemInfo::default();
    let applied = match info.detect(plugins).await {
        Ok(answer) => answer.applied,
        Err(e) => {
            tracing::error!("SYSTEM INFO: cannot ask Windows: {e}");
            Vec::new()
        }
    };
    (info, applied)
}

/// What can change while the machine runs. What is wrong is logged.
pub async fn runtime_facts(_: &Scripts) -> Option<RuntimeDetection> {
    RuntimeDetection::of_this_machine()
        .await
        .inspect_err(|e| tracing::error!("SYSTEM INFO: cannot ask Windows: {e}"))
        .ok()
}

/// Whoever asks the daemon to stop says with the request whether the machine goes down.
pub async fn is_stopping(_: &Spawner, _: ExitReason) -> bool {
    false
}

pub fn disk_space(dir: &Path) -> Option<DiskSpace> {
    let space = nd_sys::windows::volume_space(dir).ok()?;
    // the number of files has no limit, and a disk that cannot be written has no database
    Some(DiskSpace {
        total: space.total,
        free: space.free,
        inodes_total: 0,
        inodes_free: 0,
        read_only: false,
    })
}
