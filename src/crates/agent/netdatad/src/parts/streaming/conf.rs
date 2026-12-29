// SPDX-License-Identifier: GPL-3.0-or-later
//! What stream.conf and netdata.conf say of streaming.

use nd_config::Config;
use nd_config::sections::profile::Profile;
use nd_stream_proto::compression::CompressionLevels;
use nd_stream_proto::conf::{
    ConfSections, ReceiverDefaults, Replication, StreamConf, StreamDefaults,
};
use nd_streaming::{receive, send};

use crate::settings::Settings;

const DB: &str = "db";
/// `STREAM_MAX_THREADS` in C.
const THREADS_MAX: usize = 2048;
const THREADS_MIN: usize = 4;
const REPLICATION_THREADS_MAX: i64 = 256;

fn sections(config: &Config) -> ConfSections {
    let mut all = ConfSections::new();
    for section in config.section_names() {
        for (name, value) in config.read_section(&section) {
            all.set(&section, &name, &value);
        }
    }
    all
}

fn replication(config: &Config) -> Replication {
    let usual = Replication::default();
    Replication {
        enabled: config.get_bool(DB, "enable replication", usual.enabled),
        period: config.get_duration_seconds(DB, "replication period", usual.period),
        step: config.get_duration_seconds(DB, "replication step", usual.step),
    }
}

/// How many answers with history are made at once.
fn replication_threads(config: &Config, profile: Profile, cpus: usize) -> usize {
    let usual = match profile {
        Profile::Parent => i64::try_from(cpus / 3)
            .unwrap_or(REPLICATION_THREADS_MAX)
            .clamp(4, REPLICATION_THREADS_MAX),
        _ => 1,
    };
    let threads =
        config.get_number_range(DB, "replication threads", usual, 1, REPLICATION_THREADS_MAX);
    usize::try_from(threads).unwrap_or(1)
}

pub struct Read<'a> {
    settings: &'a Settings,
    sections: ConfSections,
    stream: StreamConf,
    /// Some child may come.
    pub is_parent: bool,
    foreign_keys: usize,
}

impl<'a> Read<'a> {
    pub fn new(settings: &'a Settings) -> Self {
        let sections = sections(&settings.stream);
        let defaults = StreamDefaults {
            compression_levels: if settings.defaults.fast_compression {
                CompressionLevels::FASTEST
            } else {
                CompressionLevels::default()
            },
            // `[web] ssl skip certificate verification` was meant to be the default, but C reads it too late
            verify_certificate: true,
        };
        Self {
            stream: StreamConf::load(&sections, &defaults),
            sections,
            is_parent: settings.facts.stream_parent,
            foreign_keys: settings.stream.stream_api_keys_not_uuid(),
            settings,
        }
    }

    pub fn warn(&self) {
        let stream = &self.stream;
        if stream.incomplete {
            let is_there = |value: &Option<String>| match value {
                Some(_) => "present",
                None => "missing",
            };
            tracing::error!(
                "STREAM [send]: cannot enable sending thread - missing required fields (destination: {}, api key: {})",
                is_there(&stream.destination),
                is_there(&stream.api_key)
            );
        }
        if !stream.verify_certificate {
            tracing::info!(
                priority = "notice",
                "SSL: streaming senders will skip SSL certificates verification."
            );
        }
        // a key is a secret, so only their number is told
        if self.foreign_keys > 0 {
            tracing::warn!(
                "STREAM [receive]: {} enabled API key(s) in stream.conf are not UUIDs. Streaming remains enabled; to \
                 replace a key, generate one with uuidgen and update the parent and its children.",
                self.foreign_keys
            );
        }
    }

    pub fn sender(&self, anomaly_charts: bool) -> send::Settings {
        let settings = self.settings;
        send::Settings {
            stream: self.stream.clone(),
            replication_threads: replication_threads(
                &settings.config,
                settings.profile,
                settings.threads.cpus,
            ),
            anomaly_charts,
        }
    }

    pub fn receivers(
        &self,
        dbengine_enabled: bool,
        health: &nd_health::Settings,
    ) -> receive::Settings {
        let settings = self.settings;
        let db = &settings.db;
        let number = |n: i64| i32::try_from(n).unwrap_or(i32::MAX);
        receive::Settings {
            conf: self.sections.clone(),
            stream: self.stream.clone(),
            defaults: ReceiverDefaults {
                db_mode: db.mode,
                dbengine_enabled,
                history_entries: number(db.history_entries),
                health_enabled: health.is_on,
                health_log_retention_s: health.log_retention,
                update_every: number(db.update_every),
                replication: replication(&settings.config),
            },
            accept_every: settings.config.get_duration_seconds(
                "web",
                "accept a streaming request every",
                0,
            ),
            // without a key nobody is let in, so nobody needs the threads
            threads: if self.is_parent || self.foreign_keys > 0 {
                settings
                    .threads
                    .cpus
                    .saturating_sub(1)
                    .clamp(THREADS_MIN, THREADS_MAX)
            } else {
                1
            },
        }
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
        config.set(DB, "replication threads", "1000");
        assert_eq!(replication_threads(&config, Profile::Child, 2), 256);
    }

    #[test]
    fn replication_is_configured_in_the_section_of_the_database() {
        let config = Config::new();
        assert_eq!(replication(&config), Replication::default());
        config.set(DB, "replication period", "2h");
        config.set(DB, "enable replication", "no");
        let read = replication(&config);
        assert_eq!((read.enabled, read.period, read.step), (false, 7200, 3600));
    }
}
