// SPDX-License-Identifier: GPL-3.0-or-later
//! What the two ends of streaming get from stream.conf and netdata.conf.

use nd_stream_proto::compression::CompressionLevels;
use nd_stream_proto::conf::{ConfSections, ReceiverDefaults, StreamConf, StreamDefaults};
use nd_streaming::{receive, send};

use crate::settings::{Settings, db, stream, web};

/// `STREAM_MAX_THREADS` in C.
const THREADS_MAX: usize = 2048;
const THREADS_MIN: usize = 4;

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
        let sections = stream::sections(&settings.stream);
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
            foreign_keys: stream::foreign_keys(&settings.stream),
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
            replication_threads: db::replication_threads(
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
                replication: db::replication(&settings.config),
            },
            accept_every: web::accept_streaming_every(&settings.config),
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
