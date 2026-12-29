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
