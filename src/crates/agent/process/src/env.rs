// SPDX-License-Identifier: GPL-3.0-or-later
//! The variables that C sets for plugins and scripts (`set_environment_for_plugins_and_scripts()` and the places
//! that add to it). Children also inherit the rest of the environment of the daemon.

use std::env;
use std::ffi::OsString;
use std::path::PathBuf;

use crate::system;

/// The default of `[environment variables] PATH`, from the `PATH` the daemon was started with.
pub fn default_path(inherited: Option<&str>) -> String {
    let inherited = inherited.unwrap_or(system::PATH_OF_NOBODY);
    let all = env::split_paths(inherited).chain(system::path_extra());
    // what was split is joined again, so this does not fail
    env::join_paths(all)
        .ok()
        .and_then(|path| path.into_string().ok())
        .unwrap_or_else(|| inherited.to_owned())
}

/// Absolute paths. C refuses to start when one of them is missing, which is for the daemon to check.
#[derive(Clone, Debug, Default)]
pub struct Directories {
    /// The user configuration.
    pub config: PathBuf,
    pub stock_config: PathBuf,
    pub stock_data: PathBuf,
    /// The first plugins directory.
    pub plugins: PathBuf,
    pub web: PathBuf,
    pub cache: PathBuf,
    pub lib: PathBuf,
    pub log: PathBuf,
    pub claiming: PathBuf,
    pub run: PathBuf,
    pub home: PathBuf,
}

/// What the registry tells plugins about this agent.
#[derive(Clone, Debug, Default)]
pub struct Registry {
    /// The machine GUID.
    pub unique_id: String,
    pub hostname: String,
    pub url: String,
    pub cloud_base_url: String,
}

#[derive(Clone, Debug, Default)]
pub struct PluginEnv {
    pub version: String,
    pub hostname: String,
    pub update_every: u32,
    pub directories: Directories,
    /// The plugins directories after the first one.
    pub user_plugins_dirs: Vec<PathBuf>,
    /// Empty on a host that is not monitored from a container.
    pub host_prefix: String,
    /// `[plugin:apps] jvm`; false whenever there is a host prefix.
    pub apps_jvm: bool,
    pub listen_port: String,
    pub registry: Registry,
    /// Whether the daemon charts itself.
    pub internals_monitoring: bool,
    /// See [`default_path`].
    pub path: String,
    pub pythonpath: String,
    /// `[environment variables] TZ`, `:/etc/localtime` unless set.
    pub tz: String,
    /// `MALLOC_ARENA_MAX`, where the allocator has arenas.
    pub malloc_arena_max: Option<u32>,
    /// What the logger gives children so that they log where it does.
    pub log: Vec<(&'static str, String)>,
    /// The `NETDATA_SYSTEM_*` values that `system-info.sh` reported.
    pub system_info: Vec<(String, String)>,
}

impl PluginEnv {
    pub fn variables(&self) -> Vec<(String, OsString)> {
        let d = &self.directories;
        let mut out: Vec<(String, OsString)> = Vec::with_capacity(48);
        let mut set = |name: &str, value: OsString| out.push((name.to_owned(), value));

        for (name, value) in [
            ("NETDATA_CONFIG_DIR", &d.config),
            ("NETDATA_USER_CONFIG_DIR", &d.config),
            ("NETDATA_STOCK_CONFIG_DIR", &d.stock_config),
            ("NETDATA_STOCK_DATA_DIR", &d.stock_data),
            ("NETDATA_PLUGINS_DIR", &d.plugins),
            ("NETDATA_WEB_DIR", &d.web),
            ("NETDATA_CACHE_DIR", &d.cache),
            ("NETDATA_LIB_DIR", &d.lib),
            ("NETDATA_LOG_DIR", &d.log),
            ("CLAIMING_DIR", &d.claiming),
            ("NETDATA_RUN_DIR", &d.run),
            ("HOME", &d.home),
        ] {
            set(name, system::native_path(value).into());
        }
        let mut user_dirs = OsString::new();
        for dir in &self.user_plugins_dirs {
            if !user_dirs.is_empty() {
                user_dirs.push(" ");
            }
            user_dirs.push(system::native_path(dir));
        }
        set("NETDATA_USER_PLUGINS_DIRS", user_dirs);

        let yes_no = |yes| if yes { "yes" } else { "no" };
        for (name, value) in [
            ("NETDATA_VERSION", self.version.as_str()),
            ("NETDATA_HOSTNAME", &self.hostname),
            ("NETDATA_HOST_PREFIX", &self.host_prefix),
            ("NETDATA_APPS_JVM", yes_no(self.apps_jvm)),
            ("NETDATA_LISTEN_PORT", &self.listen_port),
            ("NETDATA_REGISTRY_UNIQUE_ID", &self.registry.unique_id),
            ("NETDATA_REGISTRY_HOSTNAME", &self.registry.hostname),
            ("NETDATA_REGISTRY_URL", &self.registry.url),
            (
                "NETDATA_REGISTRY_CLOUD_BASE_URL",
                &self.registry.cloud_base_url,
            ),
            (
                "NETDATA_INTERNALS_MONITORING",
                if self.internals_monitoring {
                    "YES"
                } else {
                    "NO"
                },
            ),
            ("NETDATA_DYNCFG_RESTORE", "1"),
            ("PATH", &self.path),
            ("PYTHONPATH", &self.pythonpath),
            ("PYTHONUNBUFFERED", "1"),
            ("LC_ALL", "C"),
            ("TZ", &self.tz),
        ] {
            set(name, value.into());
        }
        set("NETDATA_UPDATE_EVERY", self.update_every.to_string().into());
        if let Some(most) = self.malloc_arena_max {
            set("MALLOC_ARENA_MAX", most.to_string().into());
        }
        for (name, value) in &self.log {
            set(name, value.into());
        }
        for (name, value) in &self.system_info {
            set(name, value.into());
        }
        system::adapt_variables(&mut out);
        out
    }
}

#[cfg(all(test, unix))]
mod tests;
