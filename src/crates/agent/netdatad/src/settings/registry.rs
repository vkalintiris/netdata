// SPDX-License-Identifier: GPL-3.0-or-later
//! `[registry]`.

use std::path::PathBuf;

use nd_config::Config;

use super::Settings;
use super::web::{self, Access};

/// `allow from` and `allow by dns`, which the web server enforces and reads among its own lists.
pub(super) fn access_list(config: &Config) -> Access {
    web::access(
        config,
        "registry",
        ("allow from", "allow by dns"),
        "*",
        "heuristic",
    )
}

impl Settings {
    /// `[registry]`.
    pub fn registry(&self) -> nd_registry::Config {
        const SECTION: &str = "registry";
        let config = &self.config;
        let enabled = if self.has_web_server() {
            config.get_bool(SECTION, "enabled", false)
        } else {
            config.set_bool(SECTION, "enabled", false);
            false
        };
        let dir = self.registry_dir();
        let usual = nd_registry::Config::new(&dir);
        let at_least_10 = |name: &str, default: usize| {
            let value =
                config.get_number_range(SECTION, name, default as i64, 10, i64::from(i32::MAX));
            usize::try_from(value).unwrap_or(default)
        };
        nd_registry::Config {
            enabled,
            db_file: config.get_filename(SECTION, "registry db file", &usual.db_file),
            log_file: config.get_filename(SECTION, "registry log file", &usual.log_file),
            save_every_entries: config
                .get_number(SECTION, "registry save db every new entries", 1_000_000)
                .max(0)
                .unsigned_abs(),
            persons_expiration_s: config.get_duration_days(
                SECTION,
                "registry expire idle persons",
                usual.persons_expiration_s,
            ),
            domain: config.get(SECTION, "registry domain", ""),
            announce: config.get(SECTION, "registry to announce", &usual.announce),
            verify_cookies: config.get_bool(SECTION, "verify browser cookies support", true),
            secure_cookies: config.get_bool(SECTION, "enable cookies SameSite and Secure", true),
            max_url_length: at_least_10("max URL length", usual.max_url_length),
            max_name_length: at_least_10("max URL name length", usual.max_name_length),
        }
    }

    pub fn registry_hostname(&self) -> String {
        self.config
            .get("registry", "registry hostname", &self.host.hostname)
    }

    /// The file with the key of the management API.
    pub fn management_key_file(&self) -> PathBuf {
        self.config.get_filename(
            "registry",
            "netdata management api key file",
            &self.directories.lib.join("netdata.api.key"),
        )
    }
}
