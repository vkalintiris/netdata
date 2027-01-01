// SPDX-License-Identifier: GPL-3.0-or-later
//! The part of the crate for Windows; `unix.rs` has the same names.

use std::borrow::Cow;
use std::path::{Path, PathBuf};

use netdata_health_engine::exec;

/// A path as the configuration, the scripts and Netdata Cloud get it.
pub(crate) fn bytes(path: PathBuf) -> Vec<u8> {
    exec::with_slashes(&path.to_string_lossy()).into_bytes()
}

/// The command that edits a file of the user, without its name. It works in PowerShell and in `cmd.exe`, if they are elevated.
pub(crate) fn editor(user_config: &Path) -> Vec<u8> {
    let directory = exec::with_slashes(&user_config.to_string_lossy());
    format!(r#"powershell -NoProfile -ExecutionPolicy Bypass -File "{directory}/edit-config.ps1""#)
        .into_bytes()
}

/// The script as it goes into the line.
pub(crate) fn script(script: &[u8]) -> Cow<'_, [u8]> {
    // one that cannot run is only named in the log, as the user wrote it
    if !nd_process::can_start(Path::new(&*String::from_utf8_lossy(script))) {
        return script.into();
    }
    // as the paths of `netdata.conf` are
    let translate = |path: &str| {
        let path = nd_config::path_of_argument(Path::new(path));
        path.to_string_lossy().into_owned()
    };
    exec::script(script, translate).into()
}

/// Memory of one script. Measured, a PowerShell that waits has 56 MiB of its own.
pub(crate) const OF_ONE_SCRIPT: u64 = 64 << 20;

/// Whether `script to execute on alarm` can run at all. The default, `alarm-notify.sh`, cannot: that is said once, and no alert
/// tries it.
pub(crate) fn is_supported(script: &Path) -> bool {
    if nd_process::can_start(script) {
        return true;
    }
    tracing::info!(
        "On Windows this Agent has no alert notifications of its own: alarm-notify.sh and other shell scripts are not supported. \
         Alerts work and reach Netdata Cloud, which can notify you. To run a program (.exe) or script (.ps1, .bat) of your own, \
         name it in 'script to execute on alarm' of section [health] in netdata.conf."
    );
    false
}
