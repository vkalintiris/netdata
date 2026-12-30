// SPDX-License-Identifier: GPL-3.0-or-later
//! What plugins and scripts find in their environment, and the timezone, which is a part of it.
//!
//! C changes its own environment and children inherit that. Here the variables are a value that is given to each
//! command: nothing can change the environment of a process that has threads. The run directory and the invocation id are
//! set in the daemon too, by [`crate::start`], as collectors read them there.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use nd_collect::modules::cgroups;
use nd_process::{Directories, PluginEnv, Registry};
use nd_system_info::timezone::{self, Sources, Timezone};

use crate::built;
use crate::settings::Settings;

const SECTION: &str = "environment variables";

fn inherited(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|v| !v.is_empty())
}

/// `TZ` for the children: that of the daemon, else the configured one.
pub fn tz(settings: &Settings) -> String {
    inherited("TZ").unwrap_or_else(|| settings.config.get(SECTION, "TZ", ":/etc/localtime"))
}

/// The timezone of the agent. `[global] timezone` overrides what is found.
pub fn timezone(settings: &Settings, tz: &str, now_s: i64) -> Timezone {
    const GLOBAL: &str = "global";
    let sources = Sources::system();
    let found = timezone::detect(&sources, Some(tz), now_s);
    let configured = settings.config.exists(GLOBAL, "timezone");
    let name = settings.config.get(GLOBAL, "timezone", &found.name);
    found.resolve(&sources, configured.then_some(&name), now_s)
}

/// What only the start knows.
pub struct Found<'a> {
    pub guid: &'a str,
    pub run_dir: &'a Path,
    pub home: PathBuf,
    pub tz: String,
    pub socket: &'a Path,
    pub log: Vec<(&'static str, String)>,
}

/// The variables of a child, without those of the system information, which a script finds that needs the others.
pub fn of_children(settings: &Settings, found: Found<'_>) -> (PluginEnv, Vec<(String, OsString)>) {
    let config = &settings.config;
    let dirs = &settings.directories;
    let (plugins, user_plugins) = match dirs.plugins.split_first() {
        Some((first, others)) => (first.clone(), others.to_vec()),
        None => Default::default(),
    };
    let path = nd_process::default_path(std::env::var("PATH").ok().as_deref());
    // a prefix that turned out to be wrong is cleared: that does not make this the host
    let is_host = config.get("global", "host access prefix", "").is_empty();
    let jvm = config.get_bool(
        "plugin:apps",
        "jvm",
        is_host && cfg!(target_arch = "x86_64"),
    );
    let env = PluginEnv {
        version: built::VERSION.to_owned(),
        hostname: settings.host.hostname.clone(),
        update_every: u32::try_from(settings.db.update_every).unwrap_or(1),
        directories: Directories {
            config: dirs.config.clone(),
            stock_config: dirs.stock_config.clone(),
            stock_data: dirs.stock_data.clone(),
            plugins,
            web: dirs.web.clone(),
            cache: dirs.cache.clone(),
            lib: dirs.lib.clone(),
            log: dirs.log.clone(),
            claiming: dirs.cloud.clone(),
            run: found.run_dir.to_path_buf(),
            home: found.home,
        },
        user_plugins_dirs: user_plugins,
        host_prefix: settings.host.access_prefix.clone(),
        apps_jvm: is_host && jvm,
        listen_port: config.get("web", "default port", "19999"),
        registry: Registry {
            unique_id: found.guid.to_owned(),
            hostname: settings.registry_hostname(),
            url: settings.registry().announce,
            cloud_base_url: settings.cloud_url(),
        },
        internals_monitoring: settings.plugins.pulse,
        path: config.get(SECTION, "PATH", &path),
        pythonpath: config.get(
            SECTION,
            "PYTHONPATH",
            &inherited("PYTHONPATH").unwrap_or_default(),
        ),
        tz: found.tz,
        malloc_arena_max: u32::try_from(settings.malloc.arena_max_for_plugins).unwrap_or(1),
        log: found.log,
        system_info: Vec::new(),
    };
    let (option, default) = cgroups::NAME_TIMEOUT;
    let name_timeout = config.get_duration_seconds("plugin:cgroups", option, default);
    let more = vec![
        (
            cgroups::NAME_TIMEOUT_VARIABLE.to_owned(),
            cgroups::name_timeout_ms(name_timeout).to_string().into(),
        ),
        (
            "NETDATA_CONF_CPUS".to_owned(),
            settings.threads.cpus.to_string().into(),
        ),
        ("NETDATA_PIPENAME".to_owned(), found.socket.into()),
        // plugins that run libuv size their pool by it
        (
            "UV_THREADPOOL_SIZE".to_owned(),
            settings.threads.worker_threads.to_string().into(),
        ),
    ];
    (env, more)
}

/// All variables of a child, shared by everything that starts one.
pub type Variables = Arc<[(String, OsString)]>;

pub fn variables(env: &PluginEnv, more: &[(String, OsString)]) -> Variables {
    env.variables()
        .into_iter()
        .chain(more.iter().cloned())
        .collect()
}
