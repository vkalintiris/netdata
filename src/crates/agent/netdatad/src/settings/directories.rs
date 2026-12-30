// SPDX-License-Identifier: GPL-3.0-or-later
//! `[directories]`: those that are not needed at once. The others are read by `nd_config::sections::directories`.

use std::path::{Path, PathBuf};

use nd_config::Config;
use nd_config::sections::directories::Directories;

use super::Settings;

const SECTION: &str = "directories";

/// `home`: `usual` is what the caller would use without the option.
pub fn home(config: &Config, usual: &Path) -> PathBuf {
    config.get_path(SECTION, "home", usual)
}

/// `alerts config` and `stock alerts config`.
pub fn alerts(config: &Config, directories: &Directories) -> (PathBuf, PathBuf) {
    let read = |name, default: PathBuf| config.get_path(SECTION, name, &default);
    (
        read("alerts config", directories.config.join("alerts.d")),
        read(
            "stock alerts config",
            directories.stock_config.join("alerts.d"),
        ),
    )
}

impl Settings {
    pub fn registry_dir(&self) -> PathBuf {
        let default = self.directories.lib.join("registry");
        self.config.get_path(SECTION, "registry", &default)
    }
}
