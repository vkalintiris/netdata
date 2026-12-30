// SPDX-License-Identifier: GPL-3.0-or-later
//! `[cloud]`, and cloud.conf, which claiming writes.

use nd_config::Config;
use nd_config::sections::directories::Directories;
use nd_config::sections::global::Threads;

use super::Settings;
use super::global::Profile;

const SECTION: &str = "cloud";

/// Reads cloud.conf, which claiming writes, over what the command line set.
pub fn load_cloud(cloud: &Config, directories: &Directories) {
    // it is there only after claiming
    let _ = cloud.load(&directories.cloud.join("cloud.conf"), true);
}

/// `scope = license manager`: Cloud may only manage licenses.
pub fn license_manager_only(config: &Config) -> bool {
    config.get(SECTION, "scope", "full") == "license manager"
}

/// `query threads`.
pub fn query_threads(config: &Config, profile: Profile, threads: &Threads) -> usize {
    let per_cpu = if profile == Profile::Parent { 2 } else { 1 };
    let wanted = (threads.cpus * per_cpu)
        .min(threads.worker_threads / 2)
        .max(6);
    config.get_number_range(
        SECTION,
        "query threads",
        wanted as i64,
        1,
        threads.worker_threads as i64,
    ) as usize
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
        query_threads(&self.config, self.profile, &self.threads)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A parent behind a slow link to Cloud raises it, so the option has to reach the pool.
    #[test]
    fn the_number_of_query_threads_is_the_users_within_the_worker_threads() {
        let threads = Threads {
            stack_size: 0,
            cpus: 4,
            worker_threads: 32,
        };
        let asked = |value: &str| {
            let config = Config::new();
            config.set("cloud", "query threads", value);
            query_threads(&config, Profile::Standalone, &threads)
        };
        assert_eq!(
            query_threads(&Config::new(), Profile::Standalone, &threads),
            6
        );
        assert_eq!(asked("20"), 20);
        assert_eq!(asked("1000"), 32);
    }
}
