// SPDX-License-Identifier: GPL-3.0-or-later
//! Salvages a damaged database into a new file (`recover_database()`), see `vendor/recover.c`.

use std::{ffi::CString, fs, path::Path};

use crate::{sys, system};

/// Recovers `database` into `scratch` and renames that over it. Failures are only logged, as in C.
pub(crate) fn recover_database(database: &Path, scratch: &Path) {
    let c_path = |path: &Path| CString::new(system::name_bytes(path)?).ok();
    let (Some(input), Some(output)) = (c_path(database), c_path(scratch)) else {
        tracing::error!("Cannot recover a database whose path SQLite cannot take");
        return;
    };
    tracing::info!("Recover {}", database.display());
    tracing::info!("     to {}", scratch.display());

    let Some((run_rc, finish_rc)) = sys::recover(&input, &output) else {
        tracing::error!("Cannot start the recovery of {}", database.display());
        return;
    };
    if run_rc == 0 {
        tracing::info!("Recover complete");
    } else {
        tracing::error!("Recover encountered an error but the database may be usable");
    }
    if finish_rc != 0 {
        tracing::error!("Recover failed to free resources");
        return;
    }
    match fs::rename(scratch, database) {
        Ok(()) => tracing::info!("Renamed {} to {}", scratch.display(), database.display()),
        Err(error) => tracing::error!("Failed to rename the recovered database: {error}"),
    }
}
