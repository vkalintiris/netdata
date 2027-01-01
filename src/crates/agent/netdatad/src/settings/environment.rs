// SPDX-License-Identifier: GPL-3.0-or-later
//! `[environment variables]`, what children find in theirs.

use nd_config::Config;

const SECTION: &str = "environment variables";

/// `TZ`, for a daemon that inherited none.
pub fn tz(config: &Config) -> String {
    config.get(SECTION, "TZ", ":/etc/localtime")
}

pub fn path(config: &Config, usual: &str) -> String {
    config.get_path_list(SECTION, "PATH", usual)
}

pub fn pythonpath(config: &Config, inherited: &str) -> String {
    config.get_path_list(SECTION, "PYTHONPATH", inherited)
}
