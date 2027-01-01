// SPDX-License-Identifier: GPL-3.0-or-later
//! The directory of the installation.

use std::env;
use std::sync::OnceLock;

use crate::install::root_of;

/// The variable by which the daemon tells its plugins the directory of the installation. The Go plugins read it too.
pub const INSTALL_ROOT_VARIABLE: &str = "NETDATA_CYGWIN_BASE_PATH";

/// The directory of the installation, for which `/` stands in the configuration: `C:\Program Files\Netdata`. It comes from the
/// place of this program, else from [`INSTALL_ROOT_VARIABLE`], else it is the directory of the program.
pub fn install_root() -> Option<&'static str> {
    static ROOT: OnceLock<Option<String>> = OnceLock::new();
    ROOT.get_or_init(|| {
        let program = env::current_exe().ok()?.into_os_string().into_string();
        root_of(
            &program.ok()?,
            env::var(INSTALL_ROOT_VARIABLE).ok().as_deref(),
        )
    })
    .as_deref()
}
