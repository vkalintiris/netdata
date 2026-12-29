// SPDX-License-Identifier: GPL-3.0-or-later

use super::*;

/// The names that a plugin of the C daemon saw, without what it inherited (`LANG`, `PWD`) and without
/// `UV_THREADPOOL_SIZE` and `NETDATA_CONF_CPUS`, which nothing reads. Taken from a plugin that printed its
/// environment, run by a C daemon built at revision 5e09cda807.
const OF_C: &str = "CLAIMING_DIR HOME LC_ALL MALLOC_ARENA_MAX NETDATA_APPS_JVM NETDATA_CACHE_DIR NETDATA_CONFIG_DIR
    NETDATA_DYNCFG_RESTORE NETDATA_ERRORS_PER_PERIOD NETDATA_ERRORS_THROTTLE_PERIOD NETDATA_HOSTNAME
    NETDATA_HOST_PREFIX NETDATA_INTERNALS_MONITORING NETDATA_INVOCATION_ID NETDATA_LIB_DIR NETDATA_LISTEN_PORT
    NETDATA_LOG_DIR NETDATA_LOG_FORMAT NETDATA_LOG_LEVEL NETDATA_LOG_METHOD NETDATA_PLUGINS_DIR
    NETDATA_REGISTRY_CLOUD_BASE_URL NETDATA_REGISTRY_HOSTNAME NETDATA_REGISTRY_UNIQUE_ID NETDATA_REGISTRY_URL
    NETDATA_RUN_DIR NETDATA_STOCK_CONFIG_DIR NETDATA_STOCK_DATA_DIR NETDATA_SYSLOG_FACILITY NETDATA_UPDATE_EVERY
    NETDATA_USER_CONFIG_DIR NETDATA_USER_PLUGINS_DIRS NETDATA_VERSION NETDATA_WEB_DIR PATH PYTHONPATH
    PYTHONUNBUFFERED TZ";

#[test]
fn the_variables_of_c() {
    let env = PluginEnv {
        // what nd_log::Logger::child_env() gives
        log: [
            "NETDATA_INVOCATION_ID",
            "NETDATA_LOG_METHOD",
            "NETDATA_LOG_FORMAT",
            "NETDATA_LOG_LEVEL",
            "NETDATA_SYSLOG_FACILITY",
            "NETDATA_ERRORS_THROTTLE_PERIOD",
            "NETDATA_ERRORS_PER_PERIOD",
        ]
        .map(|name| (name, String::new()))
        .into(),
        user_plugins_dirs: vec!["/a".into(), "/b".into()],
        ..PluginEnv::default()
    };
    let variables = env.variables();
    let mut names: Vec<&str> = variables.iter().map(|(n, _)| n.as_str()).collect();
    names.sort_unstable();
    let mut expected: Vec<&str> = OF_C.split_whitespace().collect();
    expected.sort_unstable();
    assert_eq!(names, expected);
    let dirs = variables
        .iter()
        .find(|(n, _)| n == "NETDATA_USER_PLUGINS_DIRS");
    assert_eq!(dirs.map(|(_, v)| v.to_str()), Some(Some("/a /b")));
}

#[test]
fn path_of_c() {
    assert_eq!(
        default_path(None),
        "/bin:/usr/bin:/sbin:/usr/sbin:/usr/local/bin:/usr/local/sbin"
    );
}
