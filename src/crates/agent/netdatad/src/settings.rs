// SPDX-License-Identifier: GPL-3.0-or-later
//! The options of netdata.conf that the daemon itself needs. Every option is read here with its default, so that the
//! generated configuration shows it.

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use nd_config::linux::LinuxHost;
use nd_config::sections::db::Db;
use nd_config::sections::directories::Directories;
use nd_config::sections::global::{Host, Malloc, Threads};
use nd_config::sections::logs::Logs;
use nd_config::sections::profile::{Profile, ProfileDefaults};
use nd_config::sections::pulse::Plugins;
use nd_config::sections::web::{Access, GzipStrategy, Mode};
use nd_config::sections::{db, global, logs, profile, pulse, web};
use nd_config::{Config, Facts, NetdataConf, Startup};
use nd_http::{AccessLists, AccessPattern, Gzip, HeaderSettings, TlsConfig};

use crate::built;

/// Everything read before the daemon starts its parts. Only `config` and `cloud` can change while it runs, by `netdatacli
/// write-config`. The typed fields do not follow, so a new value counts only for what reads the option after that.
pub struct Settings {
    pub config: Arc<Config>,
    pub facts: Facts,
    pub files: NetdataConf,
    pub directories: Directories,
    pub run_as_user: String,
    pub threads: Threads,
    pub logs: Logs,
    pub profile: Profile,
    pub defaults: ProfileDefaults,
    pub host: Host,
    pub malloc: Malloc,
    pub db: Db,
    pub plugins: Plugins,
    pub extended_pulse: bool,
    /// The file has a size limit of old versions for the database.
    pub legacy_disk_space: bool,
    pub stream: Config,
    pub cloud: Arc<Config>,
}

/// stream.conf, that of the user or else the stock one.
fn stream(directories: &Directories) -> Config {
    let stream = Config::new();
    if !stream.load(&directories.config.join("stream.conf"), false) {
        stream.load(&directories.stock_config.join("stream.conf"), false);
    }
    stream
}

fn with_role(mut facts: Facts, stream: &Config) -> Facts {
    facts.stream_parent = stream.stream_has_api_enabled();
    facts.stream_child = stream.get_bool("stream", "enabled", false);
    facts
}

/// stream.conf tells whether this agent is a parent or a child, which decides the default profile.
pub fn with_stream_role(facts: Facts, directories: &Directories) -> Facts {
    with_role(facts, &stream(directories))
}

/// `[sqlite]`. C shows these options only when the file has them.
pub fn sqlite(config: &Config) -> nd_sqlite::Settings {
    const SECTION: &str = "sqlite";
    let usual = nd_sqlite::Settings::default();
    let text = |name: &str, default: String| config.lookup(SECTION, name).unwrap_or(default);
    let number = |name: &str, default: i64| {
        if config.exists(SECTION, name) {
            config.get_number(SECTION, name, default)
        } else {
            default
        }
    };
    nd_sqlite::Settings {
        auto_vacuum: text("auto vacuum", usual.auto_vacuum),
        synchronous: text("synchronous", usual.synchronous),
        journal_mode: text("journal mode", usual.journal_mode),
        temp_store: text("temp store", usual.temp_store),
        journal_size_limit: number("journal size limit", usual.journal_size_limit),
        cache_size: number("cache size", usual.cache_size),
    }
}

/// Reads cloud.conf, which claiming writes, over what the command line set.
pub fn load_cloud(cloud: &Config, directories: &Directories) {
    // it is there only after claiming
    let _ = cloud.load(&directories.cloud.join("cloud.conf"), true);
}

/// This one never had an effect: the web server asks for no certificates, and streaming has an option of its own.
fn warn_of_unverified(config: &Config) {
    if config.get_bool("web", "ssl skip certificate verification", false) {
        tracing::warn!(
            "[web] 'ssl skip certificate verification' changes nothing. For streaming to a parent with a self-signed \
             certificate, set it in [stream] of stream.conf."
        );
    }
}

/// The limits of the web server on sockets come from the limit of open files, raised by then.
fn quarter_of_open_files() -> i64 {
    nix::sys::resource::getrlimit(nix::sys::resource::Resource::RLIMIT_NOFILE)
        .ok()
        .and_then(|(soft, _)| i64::try_from(soft / 4).ok())
        .unwrap_or(256)
}

/// C has as few arenas for the daemon as for the plugins, one or four: its queries take their memory in large pieces. Ours take
/// it from the allocator, and with one arena the threads of the web server mostly wait for each other. Unused memory goes
/// back in any case, see [`memory`](crate::memory). Small devices keep what C has.
fn default_arenas(config: &Config, facts: &Facts, profile: Profile) {
    const MOST: usize = 16;
    if matches!(profile, Profile::Standalone | Profile::Parent) {
        let arenas = i64::try_from(facts.system_cpus.min(MOST)).unwrap_or(1);
        // the first who asks gives the default
        config.get_number(
            "global",
            "glibc malloc arena max for netdata",
            arenas.max(1),
        );
    }
}

impl Settings {
    /// `cloud` has what the command line set for cloud.conf.
    pub fn load(config: Arc<Config>, cloud: Arc<Config>, facts: Facts, startup: Startup) -> Self {
        let directories = startup.directories;
        let stream = stream(&directories);
        let facts = with_role(facts, &stream);
        let logs = logs::load(&config, &facts, &directories.log);
        let profile = profile::detect(&config, &facts);
        let defaults = profile.defaults();
        let host = global::host(&config, &facts, &LinuxHost);
        default_arenas(&config, &facts, profile);
        let malloc = global::malloc(&config, &facts, &defaults);
        let db = db::load(&config, &defaults);
        let extended_pulse = pulse::extended(&config);
        let plugins = pulse::plugins(&config);
        load_cloud(&cloud, &directories);
        Self {
            config,
            facts,
            files: startup.files,
            directories,
            run_as_user: startup.run_as_user,
            threads: startup.threads,
            logs,
            profile,
            defaults,
            host,
            malloc,
            db,
            plugins,
            extended_pulse,
            legacy_disk_space: startup.legacy_disk_space,
            stream,
            cloud,
        }
    }

    /// The address of Netdata Cloud at the start. Later the connection knows it.
    pub fn cloud_url(&self) -> String {
        self.cloud.get("global", "url", nd_cloud::DEFAULT_URL)
    }

    /// `[cloud] query threads`
    pub fn cloud_query_threads(&self) -> usize {
        nd_config::sections::cloud::query_threads(&self.config, self.profile, &self.threads)
    }

    pub fn custom_dashboard_info(&self) -> String {
        self.config.get("web", "custom dashboard_info.js", "")
    }

    /// `stable` or `nightly`: what the installer noted, or else what the version looks like.
    pub fn release_channel(&self) -> &'static str {
        release_channel(&self.directories.config)
    }

    pub fn log_settings(&self) -> nd_log::Settings {
        let logs = &self.logs;
        let log_dir = self.directories.log.display().to_string();
        let defaults = nd_log::Settings::defaults(&log_dir, self.facts.stderr_is_journal, None);
        let number = |n: u64| u32::try_from(n).unwrap_or(u32::MAX);
        nd_log::Settings {
            facility: logs.facility.clone(),
            level: logs.level.clone(),
            flood_period: number(logs.flood_protection_period_seconds.max(0).unsigned_abs()),
            flood_logs: number(logs.flood_protection_logs),
            daemon: logs.daemon.clone(),
            collector: logs.collector.clone(),
            access: logs.access.clone(),
            health: logs.health.clone(),
            aclk: logs
                .cloud_conversation
                .clone()
                .unwrap_or_else(|| "off".to_owned()),
            host_prefix: self.host.access_prefix.clone(),
            redirect_stderr: true,
            ..defaults
        }
    }

    pub fn has_web_server(&self) -> bool {
        web::mode(&self.config) != Mode::None
    }

    /// The threads of the web server.
    pub fn web_limits(&self) -> nd_http::Limits {
        nd_http::Limits {
            threads: web::query_threads(&self.config, self.profile, self.threads.cpus),
            stack_size: usize::try_from(self.threads.stack_size).unwrap_or(1 << 20),
            ..nd_http::Limits::default()
        }
    }

    /// `[web]`, for the server.
    pub fn web_server(&self) -> nd_http::Config {
        let config = &self.config;
        let security = web::security(config, &self.directories.config);
        let listen = web::listen(config);
        warn_of_unverified(config);
        let web = web::load(config);
        let list = |access: &Access| {
            AccessPattern::new(&access.from, if access.by_dns { "yes" } else { "no" })
        };
        let seconds = |s: i64| Duration::from_secs(s.max(0).unsigned_abs());
        let max_sockets =
            config.get_number("web", "web server max sockets", quarter_of_open_files());
        nd_http::Config {
            bind_to: listen.bind_to,
            default_port: listen.default_port,
            backlog: listen.backlog,
            user: None,
            max_sockets: usize::try_from(max_sockets).unwrap_or(0),
            idle_timeout: seconds(web.idle_timeout_seconds),
            first_request_timeout: seconds(web.first_request_timeout_seconds),
            access: AccessLists {
                connections: list(&web.connections),
                dashboard: list(&web.dashboard),
                registry: list(&web.registry),
                badges: list(&web.badges),
                management: list(&web.management),
                streaming: list(&web.streaming),
                mcp: list(&web.mcp),
                netdata_conf: list(&web.netdata_conf),
            },
            headers: HeaderSettings {
                server_version: built::VERSION.to_owned(),
                x_frame_options: web.x_frame_options,
                respect_do_not_track: web.respect_do_not_track,
            },
            gzip: web.gzip.then(|| Gzip {
                level: i32::try_from(web.gzip_level).unwrap_or(3),
                strategy: match web.gzip_strategy {
                    GzipStrategy::Default => nd_http::GzipStrategy::Default,
                    GzipStrategy::Filtered => nd_http::GzipStrategy::Filtered,
                    GzipStrategy::HuffmanOnly => nd_http::GzipStrategy::HuffmanOnly,
                    GzipStrategy::Rle => nd_http::GzipStrategy::Rle,
                    GzipStrategy::Fixed => nd_http::GzipStrategy::Fixed,
                },
            }),
            tls: Some(TlsConfig {
                key: security.ssl_key,
                certificate: security.ssl_certificate,
                version: security.tls_version,
                ciphers: security.tls_ciphers,
            }),
        }
    }

    pub fn bearer_protection(&self) -> bool {
        self.config
            .get_bool("web", "bearer token protection", false)
    }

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

    pub fn registry_dir(&self) -> std::path::PathBuf {
        let default = self.directories.lib.join("registry");
        self.config.get_path("directories", "registry", &default)
    }

    pub fn registry_hostname(&self) -> String {
        self.config
            .get("registry", "registry hostname", &self.host.hostname)
    }

    /// `[statsd]`, or `None` when `[plugins] statsd` is off.
    pub fn statsd(&self) -> Option<nd_statsd::Options> {
        const SECTION: &str = "statsd";
        let config = &self.config;
        // all is read, also when it is off: `/netdata.conf` shows what was read
        let enabled = config.get_bool("plugins", "statsd", true);
        let usual = nd_statsd::Options::default();
        let number = |name: &str, default: usize| {
            let default = i64::try_from(default).unwrap_or(i64::MAX);
            usize::try_from(config.get_number(SECTION, name, default)).unwrap_or(0)
        };
        let seconds = |name: &str, default: u32| {
            let value = config.get_duration_seconds(SECTION, name, default.into());
            u32::try_from(value).unwrap_or(default)
        };
        let gaps = |name: &str| config.get_bool(SECTION, name, false);

        let least = u32::try_from(self.db.update_every).unwrap_or(1);
        let mut update_every = seconds("update every (flushInterval)", least);
        if update_every < least {
            tracing::error!(
                "STATSD: minimum flush interval {update_every} given, but the minimum is the update every of \
                 netdata. Using {least}"
            );
            update_every = least;
            config.set_duration_seconds(SECTION, "update every (flushInterval)", least.into());
        }
        let options = nd_statsd::Options {
            update_every,
            private_charts_matching: config.get(
                SECTION,
                "create private charts for metrics matching",
                "*",
            ),
            max_private_charts: number("max private charts hard limit", usual.max_private_charts),
            obsolete_after: seconds("set charts as obsolete after", 0),
            decimal_detail: config
                .get_number(SECTION, "decimal detail", usual.decimal_detail)
                .max(1),
            tcp_idle_timeout: seconds("disconnect idle tcp clients after", usual.tcp_idle_timeout),
            private_charts_hidden: config.get_bool(SECTION, "private charts hidden", false),
            percentile: config.get_double(
                SECTION,
                "histograms and timers percentile (percentThreshold)",
                usual.percentile,
            ),
            dictionary_max_unique: number(
                "dictionaries max unique dimensions",
                usual.dictionary_max_unique,
            ),
            events_dimension: config.get_bool(
                SECTION,
                "add dimension for number of events received",
                false,
            ),
            gaps: nd_statsd::Gaps {
                gauges: gaps("gaps on gauges (deleteGauges)"),
                counters: gaps("gaps on counters (deleteCounters)"),
                meters: gaps("gaps on meters (deleteMeters)"),
                sets: gaps("gaps on sets (deleteSets)"),
                histograms: gaps("gaps on histograms (deleteHistograms)"),
                timers: gaps("gaps on timers (deleteTimers)"),
                dictionaries: gaps("gaps on dictionaries (deleteDictionaries)"),
            },
            max_tcp_sockets: number("statsd server max TCP sockets", usual.max_tcp_sockets),
            listen_backlog: i32::try_from(config.get_number(
                SECTION,
                "listen backlog",
                usual.listen_backlog.into(),
            ))
            .unwrap_or(usual.listen_backlog),
            default_port: u16::try_from(config.get_number(
                SECTION,
                "default port",
                usual.default_port.into(),
            ))
            .unwrap_or(usual.default_port),
            bind_to: config.get(SECTION, "bind to", &usual.bind_to),
            internal_charts: self.plugins.pulse,
        };
        enabled.then_some(options)
    }

    /// Whether anonymous telemetry is on: no opt-out file, and no `DISABLE_TELEMETRY`.
    pub fn telemetry(&self) -> bool {
        telemetry(
            &self.directories.config,
            std::env::var_os("DISABLE_TELEMETRY").as_deref(),
        )
    }

    /// The text of `/netdata.conf`.
    pub fn generated(&self) -> String {
        self.config.generate(true)
    }
}

fn release_channel(config_dir: &Path) -> &'static str {
    let noted =
        nd_files::read_text(&config_dir.join(".environment"), 1024 * 1024).unwrap_or_default();
    let channel = noted
        .lines()
        .filter_map(|line| line.split_once('='))
        .find(|(name, _)| name.trim() == "RELEASE_CHANNEL")
        .map(|(_, value)| value.trim().trim_matches(['"', '\'']));
    match channel {
        Some("stable") => "stable",
        Some("nightly") => "nightly",
        _ if built::VERSION.contains('-') => "nightly",
        _ => "stable",
    }
}

fn telemetry(config_dir: &Path, variable: Option<&std::ffi::OsStr>) -> bool {
    let opted_out = config_dir
        .join(".opt-out-from-anonymous-statistics")
        .exists();
    !opted_out && variable.is_none_or(|v| v.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn telemetry_has_two_switches() {
        let dir = tempfile::tempdir().unwrap();
        assert!(telemetry(dir.path(), None));
        assert!(telemetry(dir.path(), Some("".as_ref())));
        assert!(!telemetry(dir.path(), Some("1".as_ref())));
        std::fs::write(dir.path().join(".opt-out-from-anonymous-statistics"), "").unwrap();
        assert!(!telemetry(dir.path(), None));
    }

    #[test]
    fn the_daemon_has_an_arena_for_each_thread_that_works() {
        let arenas = |setting: Option<&str>, profile: Profile| {
            let config = Config::new();
            if let Some(setting) = setting {
                config.set("global", "glibc malloc arena max for netdata", setting);
            }
            let facts = Facts {
                system_cpus: 8,
                ..nd_config::linux::gather(built::paths())
            };
            default_arenas(&config, &facts, profile);
            let malloc = global::malloc(&config, &facts, &profile.defaults());
            (malloc.arena_max, malloc.arena_max_for_plugins)
        };
        assert_eq!(arenas(None, Profile::Standalone), (8, 1));
        assert_eq!(arenas(None, Profile::Parent), (8, 4));
        assert_eq!(arenas(None, Profile::Iot), (1, 1));
        assert_eq!(arenas(Some("2"), Profile::Parent), (2, 4));
    }

    #[test]
    fn the_installer_notes_the_channel() {
        let dir = tempfile::tempdir().unwrap();
        let by_version = release_channel(dir.path());
        assert!(["stable", "nightly"].contains(&by_version));
        for (line, channel) in [
            ("RELEASE_CHANNEL=\"stable\"", "stable"),
            ("PREFIX=\"/x\"\nRELEASE_CHANNEL='nightly'\n", "nightly"),
            ("RELEASE_CHANNEL=other", by_version),
        ] {
            std::fs::write(dir.path().join(".environment"), line).unwrap();
            assert_eq!(release_channel(dir.path()), channel, "{line}");
        }
    }

    #[test]
    fn sqlite_options_show_only_when_the_file_has_them() {
        let config = Config::new();
        assert_eq!(sqlite(&config), nd_sqlite::Settings::default());
        assert!(!config.exists("sqlite", "cache size"));
        config.set("sqlite", "cache size", "-500");
        assert_eq!(sqlite(&config).cache_size, -500);
    }
}
