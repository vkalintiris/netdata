// SPDX-License-Identifier: GPL-3.0-or-later
//! What only Windows does; `unix.rs` has the same names.

use std::io::{IsTerminal as _, Write};
use std::path::{Path, PathBuf};

use nd_text::console::ConsoleSafe;

/// There is no `SIGPIPE`: a write to a closed pipe fails, and `main` ends on that without a message.
pub fn die_on_closed_output() {}

/// Where the entries go. A console window gets those of a log in an older code page too.
pub fn stdout() -> impl Write {
    let stdout = std::io::stdout().lock();
    let is_console = stdout.is_terminal();
    ConsoleSafe::new(stdout, is_console)
}

/// A path as the system takes it: `/etc/x` is below the directory of the installation, `/c/x` is `C:\x`.
pub fn file_path(path: &str) -> PathBuf {
    nd_config::path_of_argument(Path::new(path))
}
