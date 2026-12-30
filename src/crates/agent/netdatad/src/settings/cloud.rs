// SPDX-License-Identifier: GPL-3.0-or-later
//! `[cloud]`, and cloud.conf, which claiming writes.

use nd_config::Config;
use nd_config::sections::directories::Directories;

use super::Settings;

const SECTION: &str = "cloud";

/// Reads cloud.conf, which claiming writes, over what the command line set.
pub fn load_cloud(cloud: &Config, directories: &Directories) {
    // it is there only after claiming
    let _ = cloud.load(&directories.cloud.join("cloud.conf"), true);
}

/// `proxy`, when the file has one.
pub fn proxy(config: &Config) -> Option<String> {
    config
        .exists(SECTION, "proxy")
        .then(|| config.get(SECTION, "proxy", ""))
}

/// Makes /netdata.conf show the proxy that is used.
pub fn show_proxy(config: &Config, shown: &str) {
    if config.exists(SECTION, "proxy") {
        config.set(SECTION, "proxy", shown);
    } else {
        config.get(SECTION, "proxy", shown);
    }
}

impl Settings {
    /// The address of Netdata Cloud at the start. Later the connection knows it.
    pub fn cloud_url(&self) -> String {
        self.cloud.get("global", "url", nd_cloud::DEFAULT_URL)
    }

    /// `[cloud] query threads`
    pub fn cloud_query_threads(&self) -> usize {
        nd_config::sections::cloud::query_threads(&self.config, self.profile, &self.threads)
    }
}
