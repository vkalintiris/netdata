// SPDX-License-Identifier: GPL-3.0-or-later
//! `[db]`, as far as `nd_config::sections::db` does not read it: what streaming and the catalogue of contexts take.

use nd_config::Config;
use nd_config::sections::profile::Profile;
use nd_contexts::{CardinalityLimit, Settings as Contexts};
use nd_stream_proto::conf::Replication;

const SECTION: &str = "db";
const REPLICATION_THREADS_MAX: i64 = 256;

pub fn replication(config: &Config) -> Replication {
    let usual = Replication::default();
    Replication {
        enabled: config.get_bool(SECTION, "enable replication", usual.enabled),
        period: config.get_duration_seconds(SECTION, "replication period", usual.period),
        step: config.get_duration_seconds(SECTION, "replication step", usual.step),
    }
}

/// How many answers with history are made at once.
pub fn replication_threads(config: &Config, profile: Profile, cpus: usize) -> usize {
    let usual = match profile {
        Profile::Parent => i64::try_from(cpus / 3)
            .unwrap_or(REPLICATION_THREADS_MAX)
            .clamp(4, REPLICATION_THREADS_MAX),
        _ => 1,
    };
    let threads = config.get_number_range(
        SECTION,
        "replication threads",
        usual,
        1,
        REPLICATION_THREADS_MAX,
    );
    usize::try_from(threads).unwrap_or(1)
}

/// The limit on charts of one context that come and go.
pub fn contexts(config: &Config, has_higher_tiers: bool) -> Contexts {
    let usual = CardinalityLimit {
        keep_instances: 1000,
        min_ephemerality: 50,
    };
    let protects = config.get_bool(SECTION, "extreme cardinality protection", has_higher_tiers);
    let number = |name: &str, default: u32, min, max| {
        let value = config.get_number_range(SECTION, name, default.into(), min, max);
        u32::try_from(value).unwrap_or(default)
    };
    let limit = CardinalityLimit {
        keep_instances: number(
            "extreme cardinality keep instances",
            usual.keep_instances,
            1,
            1_000_000,
        ),
        min_ephemerality: number(
            "extreme cardinality min ephemerality",
            usual.min_ephemerality,
            0,
            100,
        ),
    };
    Contexts {
        cardinality_limit: protects.then_some(limit),
        ..Contexts::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_parent_has_more_threads_for_history() {
        let threads = |profile, cpus| replication_threads(&Config::new(), profile, cpus);
        assert_eq!(threads(Profile::Parent, 2), 4);
        assert_eq!(threads(Profile::Parent, 96), 32);
        assert_eq!(threads(Profile::Child, 96), 1);
        let config = Config::new();
        config.set(SECTION, "replication threads", "1000");
        assert_eq!(replication_threads(&config, Profile::Child, 2), 256);
    }

    #[test]
    fn replication_is_configured_in_the_section_of_the_database() {
        let config = Config::new();
        assert_eq!(replication(&config), Replication::default());
        config.set(SECTION, "replication period", "2h");
        config.set(SECTION, "enable replication", "no");
        let read = replication(&config);
        assert_eq!((read.enabled, read.period, read.step), (false, 7200, 3600));
    }

    #[test]
    fn cardinality_is_limited_only_with_higher_tiers() {
        assert_eq!(contexts(&Config::new(), false).cardinality_limit, None);
        let config = Config::new();
        config.set(SECTION, "extreme cardinality keep instances", "0");
        let limit = contexts(&config, true).cardinality_limit.unwrap();
        assert_eq!((limit.keep_instances, limit.min_ephemerality), (1, 50));
    }
}
