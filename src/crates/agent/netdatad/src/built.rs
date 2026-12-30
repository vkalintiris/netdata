// SPDX-License-Identifier: GPL-3.0-or-later
//! What the build decides: the version, which `build.rs` finds, and the default directories.
//!
//! The packaging sets the variables while it compiles this crate. Without them the directories are those of the
//! native packages.

use nd_config::BuildPaths;

macro_rules! from_build {
    ($name:literal, $default:expr) => {
        match option_env!($name) {
            Some(value) => value,
            None => $default,
        }
    };
}

pub const VERSION: &str = from_build!(
    "NETDATA_BUILD_VERSION",
    concat!("v", env!("CARGO_PKG_VERSION"))
);
/// How the build was configured, for `-W buildinfo`.
pub const CONFIGURE: &str = from_build!("NETDATA_BUILD_CONFIGURE", "cargo");

const CONFIG_DIR: &str = from_build!("NETDATA_BUILD_CONFIG_DIR", "/etc/netdata");
const STOCK_CONFIG_DIR: &str =
    from_build!("NETDATA_BUILD_STOCK_CONFIG_DIR", "/usr/lib/netdata/conf.d");
pub const STOCK_DATA_DIR: &str = from_build!("NETDATA_BUILD_STOCK_DATA_DIR", "/usr/share/netdata");
const LOG_DIR: &str = from_build!("NETDATA_BUILD_LOG_DIR", "/var/log/netdata");
const WEB_DIR: &str = from_build!("NETDATA_BUILD_WEB_DIR", "/usr/share/netdata/web");
const CACHE_DIR: &str = from_build!("NETDATA_BUILD_CACHE_DIR", "/var/cache/netdata");
pub const LIB_DIR: &str = from_build!("NETDATA_BUILD_LIB_DIR", "/var/lib/netdata");
const PLUGINS_DIR: &str = from_build!(
    "NETDATA_BUILD_PLUGINS_DIR",
    "/usr/libexec/netdata/plugins.d"
);

pub fn paths() -> BuildPaths {
    BuildPaths {
        config: CONFIG_DIR.into(),
        stock_config: STOCK_CONFIG_DIR.into(),
        stock_data: STOCK_DATA_DIR.into(),
        log: LOG_DIR.into(),
        web: WEB_DIR.into(),
        cache: CACHE_DIR.into(),
        varlib: LIB_DIR.into(),
        plugins: PLUGINS_DIR.into(),
    }
}
