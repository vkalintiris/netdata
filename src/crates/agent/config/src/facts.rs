// SPDX-License-Identifier: GPL-3.0-or-later
//! What the configuration needs to know about the build and the machine. [`crate::linux`] gathers it; tests make
//! it up.

use std::path::PathBuf;

/// The directories compiled into the daemon (`CONFIG_DIR`, `LIBCONFIG_DIR`, … of the C build).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BuildPaths {
    pub config: PathBuf,
    pub stock_config: PathBuf,
    pub stock_data: PathBuf,
    pub log: PathBuf,
    pub web: PathBuf,
    pub cache: PathBuf,
    pub varlib: PathBuf,
    pub plugins: PathBuf,
}

/// RAM in bytes, as the daemon's cgroup sees it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Memory {
    pub total: u64,
    pub available: u64,
}

#[derive(Clone, Debug)]
pub struct Facts {
    pub paths: BuildPaths,
    /// Online processors of the system.
    pub system_cpus: usize,
    /// Processors of the daemon's cpuset, if it has one.
    pub cpuset_cpus: Option<usize>,
    pub memory: Option<Memory>,
    /// The stack a new thread gets when nothing says otherwise.
    pub default_stack_size: u64,
    pub is_root: bool,
    /// The name of the current user, empty when unknown.
    pub username: String,
    pub hostname: String,
    /// `NETDATA_LOG_LEVEL`.
    pub log_level_env: Option<String>,
    pub stderr_is_journal: bool,
    /// stream.conf has an enabled API key, so children may connect.
    pub stream_parent: bool,
    /// stream.conf sends to a parent.
    pub stream_child: bool,
}

/// The host's filesystem, mounted somewhere else when the daemon runs in a container.
pub trait HostFs {
    /// The contents of `<prefix>/etc/hostname`, or why `prefix` is not a host root. Not called for an empty prefix.
    fn hostname_under(&self, prefix: &str) -> Result<Option<String>, String>;
}
