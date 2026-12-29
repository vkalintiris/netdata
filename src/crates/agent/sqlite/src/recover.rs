// SPDX-License-Identifier: GPL-3.0-or-later
//! Salvages a damaged database into a new file (`recover_database()`), see `vendor/recover.c`.

use std::{
    ffi::{CString, c_char, c_int},
    fs,
    os::unix::ffi::OsStrExt,
    path::Path,
};

unsafe extern "C" {
    fn nd_sqlite_recover(
        input: *const c_char,
        output: *const c_char,
        run_rc: *mut c_int,
        finish_rc: *mut c_int,
    ) -> c_int;
}

/// Recovers `database` into `scratch` and renames that over it. Failures are only logged, as in C.
pub(crate) fn recover_database(database: &Path, scratch: &Path) {
    let c_path = |path: &Path| CString::new(path.as_os_str().as_bytes());
    let (Ok(input), Ok(output)) = (c_path(database), c_path(scratch)) else {
        tracing::error!("Cannot recover a database whose path has a NUL byte");
        return;
    };
    tracing::info!("Recover {}", database.display());
    tracing::info!("     to {}", scratch.display());

    let (mut run_rc, mut finish_rc) = (0, 0);
    // SAFETY: two NUL terminated strings and two integers that live through the call; the function keeps none
    // of the pointers.
    let started =
        unsafe { nd_sqlite_recover(input.as_ptr(), output.as_ptr(), &mut run_rc, &mut finish_rc) };
    if started == 0 {
        tracing::error!("Cannot start the recovery of {}", database.display());
        return;
    }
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
