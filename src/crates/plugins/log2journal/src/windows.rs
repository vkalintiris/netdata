// SPDX-License-Identifier: GPL-3.0-or-later
//! What only Windows does; `unix.rs` has the same names.

use std::path::{Path, PathBuf};

/// There is no `SIGPIPE`: a write to a closed pipe fails, and `main` ends on that without a message.
pub fn die_on_closed_output() {}

/// A path as the system takes it: `/etc/x` is below the directory of the installation, `/c/x` is `C:\x`.
pub fn file_path(path: &str) -> PathBuf {
    nd_config::path_of_argument(Path::new(path))
}
