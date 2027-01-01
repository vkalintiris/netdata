// SPDX-License-Identifier: GPL-3.0-or-later
//! The part of the crate for Windows; `unix.rs` has the same names.

use std::sync::OnceLock;

use nd_sys::windows::registry;
use nd_text::split::Delimiters;

use crate::{BuildPaths, Facts, paths};

/// What `/` of a path in the configuration stands for: the install directory, from the place of the program.
pub fn install_prefix() -> Option<&'static str> {
    static PREFIX: OnceLock<Option<String>> = OnceLock::new();
    PREFIX
        .get_or_init(|| {
            let prefix = std::env::current_exe()
                .ok()
                .and_then(|program| program.into_os_string().into_string().ok())
                .and_then(|program| paths::install_prefix(&program));
            if prefix.is_none() {
                tracing::error!(
                    "CONFIG: cannot tell the install directory from the place of the program, paths stay as written"
                );
            }
            prefix
        })
        .as_deref()
}

/// The event log of Windows, as C has it.
pub const EVENT_LOG: Option<&str> = Some("etw");

/// A backslash separates the names of a path, and escapes nothing.
pub const QUOTED_PATHS: Delimiters = Delimiters::WindowsPaths;

/// The name that `run as user` shows; the daemon does not change its user here. A service of the system finds the name
/// of the computer with a `$` there, which C calls `SYSTEM`.
fn username() -> String {
    let name = std::env::var("USERNAME").unwrap_or_default();
    if name.ends_with('$') {
        "SYSTEM".to_string()
    } else {
        name
    }
}

/// The DNS name of the computer, else its NetBIOS name, else the id of the installation of Windows.
fn hostname() -> String {
    const NAMES: [(&str, &str); 3] = [
        (
            r"SYSTEM\CurrentControlSet\Services\Tcpip\Parameters",
            "Hostname",
        ),
        (
            r"SYSTEM\CurrentControlSet\Control\ComputerName\ActiveComputerName",
            "ComputerName",
        ),
        (r"SOFTWARE\Microsoft\Cryptography", "MachineGuid"),
    ];
    NAMES
        .iter()
        .filter_map(|(key, value)| registry::text(key, value).ok())
        .find(|name| !name.trim().is_empty())
        .unwrap_or_default()
}

/// The facts of this process and machine. The directories of the build are written as on Unix, and are those below the
/// install directory. The stream role stays false: only the reader of stream.conf knows it.
pub fn gather(build: BuildPaths) -> Facts {
    let system_cpus = nd_sys::cpus()
        .or_else(|| std::thread::available_parallelism().ok().map(Into::into))
        .unwrap_or(1);

    Facts {
        paths: match install_prefix() {
            Some(prefix) => paths::build_paths(&build, prefix),
            None => build,
        },
        system_cpus,
        cpuset_cpus: nd_sys::cpuset(),
        memory: nd_sys::memory(),
        default_stack_size: nd_sys::thread_stack_size(),
        is_root: false,
        username: username(),
        hostname: hostname(),
        log_level_env: std::env::var("NETDATA_LOG_LEVEL").ok(),
        stderr_is_journal: false,
        stream_parent: false,
        stream_child: false,
    }
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    use crate::Config;

    #[test]
    fn paths_of_msys_are_read_as_those_of_windows() {
        let config = Config::new();
        config.set("directories", "cache", "/d/netdata/cache");
        config.set("directories", "plugins", "\"/c/a\" \"C:\\b\\\"");
        let cache = config.get_path("directories", "cache", Path::new("/var/cache/netdata"));
        assert_eq!(cache, PathBuf::from(r"D:\netdata\cache"));
        let plugins = config.get_quoted_paths("directories", "plugins", "", 20);
        assert_eq!(plugins, [r"C:\a", r"C:\b"].map(PathBuf::from));
    }
}
