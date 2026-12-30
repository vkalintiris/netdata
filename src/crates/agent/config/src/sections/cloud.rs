// SPDX-License-Identifier: GPL-3.0-or-later
//! `[cloud]`.

use super::global::Threads;
use super::profile::Profile;
use crate::Config;

pub fn query_threads(config: &Config, profile: Profile, threads: &Threads) -> usize {
    let per_cpu = if profile == Profile::Parent { 2 } else { 1 };
    let wanted = (threads.cpus * per_cpu)
        .min(threads.worker_threads / 2)
        .max(6);
    config.get_number_range(
        "cloud",
        "query threads",
        wanted as i64,
        1,
        threads.worker_threads as i64,
    ) as usize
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
