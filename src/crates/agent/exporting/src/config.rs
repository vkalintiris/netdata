// SPDX-License-Identifier: GPL-3.0-or-later
//! `exporting.conf`: reading the file, and its typed form.

use std::path::Path;
use std::time::Duration;

use nd_text::pattern::{PrefixMode, Separators, SimplePattern};

const GLOBAL: &str = "exporting:global";
const PROMETHEUS: &str = "prometheus:exporter";

/// One `[name]` section of the file, as written, with its options in order.
#[derive(Clone, Debug, Default)]
pub(crate) struct Section {
    pub name: String,
    pub options: Vec<(String, String)>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum DataSource {
    AsCollected,
    #[default]
    Average,
    Sum,
}

impl DataSource {
    /// The spellings of the configuration and of the `data` query parameter.
    pub(crate) fn from_name(name: &str) -> Option<Self> {
        match name {
            "raw" | "as collected" | "as-collected" | "as_collected" | "ascollected" => {
                Some(Self::AsCollected)
            }
            "average" => Some(Self::Average),
            "sum" | "volume" => Some(Self::Sum),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Transport {
    Plain,
    Http,
    Https,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Connector {
    Graphite(Transport),
    Json(Transport),
    /// `Plain` is the telnet protocol.
    OpenTsdb(Transport),
    RemoteWrite {
        tls: bool,
        path: String,
    },
    MongoDb {
        database: String,
        collection: String,
    },
}

impl Connector {
    /// The name `/api/v1/info` reports.
    pub(crate) fn info_name(&self) -> &'static str {
        match self {
            Self::Graphite(Transport::Plain) => "Graphite",
            Self::Graphite(_) => "GraphiteHTTP",
            Self::Json(Transport::Plain) => "JSON",
            Self::Json(_) => "JSONHTTP",
            Self::OpenTsdb(Transport::Plain) => "OpenTSDB",
            Self::OpenTsdb(_) => "OpenTSDBHTTP",
            Self::RemoteWrite { .. } => "PrometheusRemoteWrite",
            Self::MongoDb { .. } => "MongoDB",
        }
    }

    pub(crate) fn default_port(&self) -> u16 {
        match self {
            Self::Graphite(_) => 2003,
            Self::Json(_) => 5448,
            Self::OpenTsdb(_) => 4242,
            Self::RemoteWrite { tls: true, .. } => 443,
            Self::RemoteWrite { tls: false, .. } => 80,
            Self::MongoDb { .. } => 27017,
        }
    }

    pub(crate) fn tls(&self) -> bool {
        matches!(
            self,
            Self::Graphite(Transport::Https)
                | Self::Json(Transport::Https)
                | Self::OpenTsdb(Transport::Https)
                | Self::RemoteWrite { tls: true, .. }
        )
    }
}

/// Which host labels are sent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct LabelOptions {
    pub(crate) configured: bool,
    pub(crate) automatic: bool,
}

impl LabelOptions {
    pub(crate) fn any(self) -> bool {
        self.configured || self.automatic
    }

    pub(crate) fn accepts(self, label: &crate::Label<'_>) -> bool {
        (self.configured && label.configured) || (self.automatic && label.automatic)
    }
}

/// A `[type:instance]` section that is enabled.
#[derive(Clone, Debug)]
pub struct Instance {
    pub name: String,
    pub(crate) connector: Connector,
    /// As configured: a list separated by spaces or commas, or a MongoDB URI.
    pub(crate) destination: String,
    /// User name and password of HTTP basic authentication.
    pub(crate) auth: Option<(String, String)>,
    pub(crate) source: DataSource,
    pub(crate) send_names: bool,
    pub(crate) labels: LabelOptions,
    pub(crate) send_variables: bool,
    pub(crate) prefix: String,
    /// What localhost is called at the destination.
    pub(crate) hostname: String,
    pub(crate) update_every: u32,
    /// How many batches are kept while the destination cannot be reached. At least one.
    pub(crate) buffer_on_failures: usize,
    /// The limit of connecting, of writing a batch and of its reply; [`Duration::MAX`] is none.
    pub(crate) timeout: Duration,
    pub(crate) charts: SimplePattern,
    pub(crate) hosts: SimplePattern,
}

/// `[prometheus:exporter]`: the defaults of `/api/v1/allmetrics`.
#[derive(Clone, Debug)]
pub struct PullConfig {
    pub(crate) source: DataSource,
    pub(crate) send_names: bool,
    pub(crate) labels: LabelOptions,
    pub(crate) update_every: u32,
    pub(crate) charts: SimplePattern,
    pub(crate) prefix: String,
    pub(crate) label_prefix: String,
}

#[derive(Clone, Debug)]
pub struct Config {
    /// `[exporting:global] enabled`, which `/api/v1/info` reports.
    pub enabled: bool,
    /// In the order of the file.
    pub instances: Vec<Instance>,
    pub prometheus: PullConfig,
}

fn pattern(list: &str) -> SimplePattern {
    SimplePattern::new(list, Separators::Whitespace, PrefixMode::Exact, true)
}

fn boolean(value: &str) -> bool {
    ["yes", "true", "on", "auto", "on demand"]
        .iter()
        .any(|yes| value.eq_ignore_ascii_case(yes))
}

/// Decimal or `0x` hex, as in `netdata.conf`, for the values that are never negative here.
fn number(value: &str) -> i64 {
    let value = value.trim_start();
    let (negative, value) = match value.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, value.strip_prefix('+').unwrap_or(value)),
    };
    let (radix, digits) = match value
        .strip_prefix("0x")
        .or_else(|| value.strip_prefix("0X"))
    {
        Some(hex) => (16, hex),
        None => (10, value),
    };
    let end = digits
        .find(|c: char| !c.is_digit(radix))
        .unwrap_or(digits.len());
    let magnitude = digits
        .get(..end)
        .filter(|d| !d.is_empty())
        .map_or(0, |d| i64::from_str_radix(d, radix).unwrap_or(i64::MAX));
    if negative { -magnitude } else { magnitude }
}

/// `timeout ms`. Zero is no limit, as in C. C takes what is no number for zero too; here that, and a negative
/// number, give the default.
fn time_limit(value: Option<&str>) -> Duration {
    const DEFAULT: Duration = Duration::from_secs(10);
    let Some(value) = value else {
        return DEFAULT;
    };
    let digits = value.trim_start();
    let digits = digits.strip_prefix(['+', '-']).unwrap_or(digits);
    let milliseconds = digits
        .starts_with(|c: char| c.is_ascii_digit())
        .then(|| u64::try_from(number(value)).ok())
        .flatten();
    match milliseconds {
        Some(0) => Duration::MAX,
        Some(milliseconds) => Duration::from_millis(milliseconds),
        None => {
            tracing::error!("EXPORTING: invalid timeout '{value}', using the default");
            DEFAULT
        }
    }
}

/// The options of one section, falling back to another.
#[derive(Clone, Copy)]
struct Options<'a> {
    own: &'a [(String, String)],
    global: &'a [(String, String)],
}

impl<'a> Options<'a> {
    fn get(&self, name: &str) -> Option<&'a str> {
        // the last of repeated lines wins
        let find = |list: &'a [(String, String)]| {
            list.iter()
                .rev()
                .find(|(n, _)| n == name)
                .map(|(_, v)| v.as_str())
        };
        find(self.own).or_else(|| find(self.global))
    }

    fn text(&self, name: &str, default: &str) -> String {
        self.get(name).unwrap_or(default).to_string()
    }

    fn flag(&self, name: &str, default: bool) -> bool {
        self.get(name).map_or(default, boolean)
    }

    fn number(&self, name: &str, default: i64) -> i64 {
        self.get(name).map_or(default, number)
    }

    fn update_every(&self) -> u32 {
        u32::try_from(self.number("update every", 10).max(1)).unwrap_or(u32::MAX)
    }

    fn source(&self) -> DataSource {
        let name = self.get("data source").unwrap_or("average");
        DataSource::from_name(name).unwrap_or_else(|| {
            tracing::error!("EXPORTING: invalid data source method '{name}'.");
            DataSource::Average
        })
    }

    fn labels(&self) -> LabelOptions {
        LabelOptions {
            configured: self.flag("send configured labels", true),
            automatic: self.flag("send automatic labels", false),
        }
    }
}

fn connector(kind: &str, options: &Options<'_>) -> Option<Connector> {
    use Transport::{Http, Https, Plain};
    Some(match kind {
        "graphite" | "graphite:plaintext" => Connector::Graphite(Plain),
        "graphite:http" => Connector::Graphite(Http),
        "graphite:https" => Connector::Graphite(Https),
        "json" | "json:plaintext" => Connector::Json(Plain),
        "json:http" => Connector::Json(Http),
        "json:https" => Connector::Json(Https),
        "opentsdb" | "opentsdb:telnet" => Connector::OpenTsdb(Plain),
        "opentsdb:http" => Connector::OpenTsdb(Http),
        "opentsdb:https" => Connector::OpenTsdb(Https),
        "prometheus_remote_write"
        | "prometheus_remote_write:http"
        | "prometheus_remote_write:https" => {
            let mut path = options.text("remote write URL path", "/receive");
            if !path.starts_with('/') {
                path.insert(0, '/');
            }
            Connector::RemoteWrite {
                tls: kind.ends_with(":https"),
                path,
            }
        }
        "mongodb" | "mongodb:plaintext" => Connector::MongoDb {
            database: options.text("database", ""),
            collection: options.text("collection", ""),
        },
        _ => return None,
    })
}

/// The two sections of defaults may be written in parts, which are one section. Of an instance the first section
/// counts, as for the C daemon and `nd-config`: a repeated one is reported and ignored.
fn merged(sections: &[Section]) -> Vec<Section> {
    let mut merged: Vec<Section> = Vec::new();
    for section in sections {
        let shared = section.name == GLOBAL || section.name == PROMETHEUS;
        match merged.iter_mut().find(|s| shared && s.name == section.name) {
            Some(known) => known.options.extend(section.options.iter().cloned()),
            None => merged.push(section.clone()),
        }
    }
    merged
}

impl Config {
    /// Reads exporting.conf, that of the user or else the stock one. `hostname` is the configured hostname of the daemon.
    pub fn load(user_directory: &Path, stock_directory: &Path, hostname: &str) -> Self {
        let file = nd_config::Config::new();
        if !file.load(&user_directory.join("exporting.conf"), false) {
            file.load(&stock_directory.join("exporting.conf"), false);
        }
        let shared = [GLOBAL, PROMETHEUS].map(|name| Section {
            name: name.to_owned(),
            options: file.read_section(name),
        });
        // the file has them as `[connector:instance]`
        let instances = file
            .connector_instances()
            .into_iter()
            .map(|(connector, instance)| Section {
                name: format!("{connector}:{instance}"),
                options: file.read_section(&instance),
            });
        let sections: Vec<Section> = shared.into_iter().chain(instances).collect();
        Self::from_sections(&sections, hostname)
    }

    /// `sections` are those of `exporting.conf` in the order of the file, with the names as written
    /// (`graphite:http:name`). `hostname` is the configured hostname of the daemon.
    pub(crate) fn from_sections(sections: &[Section], hostname: &str) -> Self {
        let sections = merged(sections);
        let options_of = |name: &str| {
            sections
                .iter()
                .find(|s| s.name == name)
                .map_or(&[][..], |s| &s.options)
        };
        let global = options_of(GLOBAL);
        let global_only = Options {
            own: global,
            global: &[],
        };
        let hostname = global_only.text("hostname", hostname);

        let pull = Options {
            own: options_of(PROMETHEUS),
            global,
        };
        let prometheus = PullConfig {
            source: pull.source(),
            send_names: pull.flag("send names instead of ids", true),
            labels: pull.labels(),
            update_every: pull.update_every(),
            charts: pattern(pull.get("send charts matching").unwrap_or("*")),
            prefix: pull.text("prefix", "netdata"),
            label_prefix: pull.text("netdata label prefix", ""),
        };

        let mut instances: Vec<Instance> = Vec::new();
        let mut taken: Vec<String> = Vec::new();
        let mut unnamed = 0;
        for section in &sections {
            if section.name == GLOBAL || section.name == PROMETHEUS {
                continue;
            }
            // the split is at the last `:`; a bare connector type is no instance
            let Some((kind, name)) = section.name.rsplit_once(':') else {
                tracing::error!(
                    "Section ({}) does not specify a valid connector",
                    section.name
                );
                continue;
            };
            let options = Options {
                own: &section.options,
                global,
            };
            let bare = connector(&section.name, &options).is_some();
            let Some(connector) = connector(kind, &options).filter(|_| !bare) else {
                tracing::error!(
                    "Section ({}) does not specify a valid connector",
                    section.name
                );
                continue;
            };
            let name = if name.is_empty() {
                unnamed += 1;
                format!("instance_{unnamed}")
            } else {
                name.to_string()
            };
            if taken.contains(&name) {
                tracing::error!("Instance ({name}) already exists");
                continue;
            }
            taken.push(name.clone());
            // an empty section is not an instance, even when `enabled` is inherited
            if section.options.is_empty() || !options.flag("enabled", false) {
                continue;
            }
            if cfg!(not(feature = "mongodb")) && matches!(connector, Connector::MongoDb { .. }) {
                tracing::error!("EXPORTING: MongoDB support isn't compiled");
                continue;
            }
            let username = options.text("username", "");
            let password = options.text("password", "");
            let update_every = options.update_every();
            // for MongoDB the C daemon takes the time limit from the intervals, not from `timeout ms`
            let timeout = match connector {
                Connector::MongoDb { .. } if update_every >= 2 => {
                    Duration::from_millis(u64::from(global_only.update_every()) * 1000 - 500)
                }
                Connector::MongoDb { .. } => Duration::from_secs(1),
                _ => time_limit(options.get("timeout ms")),
            };
            instances.push(Instance {
                destination: options.text("destination", "localhost"),
                auth: (!username.is_empty() || !password.is_empty())
                    .then_some((username, password)),
                source: options.source(),
                send_names: options.flag("send names instead of ids", true),
                labels: options.labels(),
                send_variables: options.flag("send variables", true),
                prefix: options.text("prefix", "netdata"),
                hostname: options.text("hostname", &hostname),
                update_every,
                buffer_on_failures: usize::try_from(
                    options.number("buffer on failures", 10).max(1),
                )
                .unwrap_or(1),
                timeout,
                charts: pattern(options.get("send charts matching").unwrap_or("*")),
                hosts: pattern(options.get("send hosts matching").unwrap_or("localhost *")),
                name,
                connector,
            });
        }

        Self {
            enabled: global_only.flag("enabled", false),
            instances,
            prometheus,
        }
    }

    /// `exporting-connectors` of `/api/v1/info`: the last instance of the file first, as the C daemon lists them.
    pub fn info_connectors(&self) -> String {
        let names: Vec<&str> = self
            .instances
            .iter()
            .rev()
            .map(|i| i.connector.info_name())
            .collect();
        names.join("|")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn section(name: &str, options: &[(&str, &str)]) -> Section {
        Section {
            name: name.to_string(),
            options: options
                .iter()
                .map(|(n, v)| (n.to_string(), v.to_string()))
                .collect(),
        }
    }

    #[test]
    fn the_file_of_the_user_comes_before_the_stock_one() {
        let dir = tempfile::tempdir().unwrap();
        let (user, stock) = (dir.path().join("user"), dir.path().join("stock"));
        let write = |directory: &Path, name: &str| {
            std::fs::create_dir(directory).unwrap();
            let text = format!(
                "[exporting:global]\nenabled = yes\n[json:http:{name}]\nenabled = yes\ndestination = localhost\n"
            );
            std::fs::write(directory.join("exporting.conf"), text).unwrap();
        };
        let names = || {
            let read = Config::load(&user, &stock, "box");
            assert!(read.enabled);
            let names = read.instances.into_iter().map(|instance| instance.name);
            names.collect::<Vec<_>>()
        };
        write(&stock, "stock");
        assert_eq!(names(), ["stock"]);
        write(&user, "own");
        assert_eq!(names(), ["own"]);
    }

    #[test]
    fn instances_and_inheritance() {
        let config = Config::from_sections(
            &[
                section(
                    "exporting:global",
                    &[("enabled", "yes"), ("update every", "5s")],
                ),
                section("graphite", &[("destination", "nowhere")]),
                section("graphite:http", &[("destination", "nowhere")]),
                section("graphite:http:web", &[("data source", "raw")]),
                section("json:", &[("hostname", "j"), ("timeout ms", "0x10")]),
                section("opentsdb:off", &[("enabled", "no")]),
                section("opentsdb:empty", &[]),
                section("graphite:web", &[("destination", "other")]),
                section(
                    "prometheus_remote_write:https:rw",
                    &[
                        ("remote write URL path", "push"),
                        ("buffer on failures", "0"),
                        ("username", "u"),
                    ],
                ),
                section("nothing:x", &[("destination", "nowhere")]),
            ],
            "box",
        );
        let names: Vec<&str> = config.instances.iter().map(|i| i.name.as_str()).collect();
        assert_eq!(names, ["web", "instance_1", "rw"]);
        let [web, json, rw] = config.instances.as_slice() else {
            panic!("three instances")
        };
        assert_eq!(web.connector, Connector::Graphite(Transport::Http));
        assert_eq!(web.source, DataSource::AsCollected);
        assert_eq!(
            (web.update_every, web.hostname.as_str(), &web.auth),
            (5, "box", &None)
        );
        assert_eq!(web.destination, "localhost");
        assert_eq!(
            (json.hostname.as_str(), json.timeout),
            ("j", Duration::from_millis(16))
        );
        assert_eq!(
            rw.connector,
            Connector::RemoteWrite {
                tls: true,
                path: "/push".into()
            }
        );
        assert_eq!(rw.buffer_on_failures, 1);
        assert_eq!(rw.auth, Some(("u".into(), String::new())));
        assert!(rw.hosts.matches("localhost") && rw.hosts.matches("child"));
        assert_eq!(
            config.info_connectors(),
            "PrometheusRemoteWrite|JSON|GraphiteHTTP"
        );
        assert_eq!(config.prometheus.update_every, 5);
        assert!(config.enabled);
    }

    #[test]
    fn time_limits() {
        let limit = |value| {
            let config = Config::from_sections(
                &[section(
                    "graphite:x",
                    &[("enabled", "yes"), ("timeout ms", value)],
                )],
                "box",
            );
            config.instances.first().map(|i| i.timeout)
        };
        assert_eq!(limit("250"), Some(Duration::from_millis(250)));
        assert_eq!(limit("0"), Some(Duration::MAX));
        for invalid in ["", "soon", "-5"] {
            assert_eq!(limit(invalid), Some(Duration::from_secs(10)), "{invalid:?}");
        }
    }

    #[test]
    fn a_number_with_a_leading_zero_is_decimal() {
        let options = [
            ("enabled", "yes"),
            ("update every", "010"),
            ("buffer on failures", "012"),
            ("timeout ms", "0100"),
        ];
        let config = Config::from_sections(&[section("graphite:x", &options)], "box");
        let read = config
            .instances
            .first()
            .map(|i| (i.update_every, i.buffer_on_failures, i.timeout));
        assert_eq!(read, Some((10, 12, Duration::from_millis(100))));
    }

    #[test]
    fn the_first_section_of_an_instance_counts() {
        let config = Config::from_sections(
            &[
                section("exporting:global", &[("prefix", "a")]),
                section("graphite:x", &[("enabled", "yes"), ("destination", "one")]),
                section("graphite:x", &[("destination", "two")]),
                section("exporting:global", &[("prefix", "b")]),
            ],
            "box",
        );
        let seen: Vec<(&str, &str)> = config
            .instances
            .iter()
            .map(|i| (i.destination.as_str(), i.prefix.as_str()))
            .collect();
        assert_eq!(seen, [("one", "b")]);
    }

    #[test]
    fn nothing_is_enabled_by_default() {
        let config = Config::from_sections(&[section("graphite:x", &[("prefix", "p")])], "box");
        assert!(config.instances.is_empty() && !config.enabled);
        assert_eq!(config.prometheus.prefix, "netdata");
        assert_eq!(config.prometheus.source, DataSource::Average);
    }
}
