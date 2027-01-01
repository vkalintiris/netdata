// SPDX-License-Identifier: GPL-3.0-or-later
//! The part of the crate for Unix; `windows.rs` has the same names.

use std::borrow::Cow;
use std::ffi::OsString;
use std::os::unix::ffi::{OsStrExt as _, OsStringExt as _};
use std::path::{Path, PathBuf};

/// A path as the configuration, the scripts and Netdata Cloud get it.
pub(crate) fn bytes(path: PathBuf) -> Vec<u8> {
    path.into_os_string().into_vec()
}

/// The command that edits a file of the user, without its name.
pub(crate) fn editor(user_config: &Path) -> Vec<u8> {
    [
        b"sudo ",
        user_config.as_os_str().as_bytes(),
        b"/edit-config",
    ]
    .concat()
}

/// The script as it goes into the line of the shell.
pub(crate) fn script(exec: &[u8]) -> Cow<'_, [u8]> {
    exec.into()
}

/// The line as the shell gets it.
pub(crate) fn line(line: &[u8]) -> OsString {
    OsString::from_vec(line.to_vec())
}

/// Memory of one script. Measured, one that waits has 5.6 MiB of its own, without the program that sends: a shell that has read
/// `alarm-notify.sh`, and a child.
pub(crate) const OF_ONE_SCRIPT: u64 = 8 << 20;

/// Whether `script to execute on alarm` can run at all. Here each start tells.
pub(crate) fn is_supported(_script: &Path, _default: &Path) -> bool {
    true
}
