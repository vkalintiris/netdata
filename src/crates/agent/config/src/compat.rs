// SPDX-License-Identifier: GPL-3.0-or-later
//! Options under the names and in the sections older agents used (`netdata_conf_backwards_compatibility()`).

use nd_base::STORAGE_TIERS;

use crate::Config;

/// `(section, name)` before and after.
type Move = ((&'static str, &'static str), (&'static str, &'static str));

#[rustfmt::skip]
const MOVES: &[Move] = &[
    (("global", "http port listen backlog"), ("web", "listen backlog")),
    (("global", "bind socket to IP"), ("web", "bind to")),
    (("global", "bind to"), ("web", "bind to")),
    (("global", "port"), ("web", "default port")),
    (("global", "default port"), ("web", "default port")),
    (("global", "disconnect idle web clients after seconds"), ("web", "disconnect idle clients after seconds")),
    (("global", "respect web browser do not track policy"), ("web", "respect do not track policy")),
    (("global", "web x-frame-options header"), ("web", "x-frame-options response header")),
    (("global", "enable web responses gzip compression"), ("web", "enable gzip compression")),
    (("global", "web compression strategy"), ("web", "gzip compression strategy")),
    (("global", "web compression level"), ("web", "gzip compression level")),
    (("global", "config directory"), ("directories", "config")),
    (("global", "stock config directory"), ("directories", "stock config")),
    (("global", "stock data directory"), ("directories", "stock data")),
    (("global", "log directory"), ("directories", "log")),
    (("global", "web files directory"), ("directories", "web")),
    (("global", "cache directory"), ("directories", "cache")),
    (("global", "lib directory"), ("directories", "lib")),
    (("global", "home directory"), ("directories", "home")),
    (("global", "lock directory"), ("directories", "lock")),
    (("global", "plugins directory"), ("directories", "plugins")),
    (("health", "health configuration directory"), ("directories", "health config")),
    (("health", "stock health configuration directory"), ("directories", "stock health config")),
    (("registry", "registry db directory"), ("directories", "registry")),
    (("global", "error log"), ("logs", "error")),
    (("global", "access log"), ("logs", "access")),
    (("global", "facility log"), ("logs", "facility")),
    (("global", "errors flood protection period"), ("logs", "errors flood protection period")),
    (("global", "errors to trigger flood protection"), ("logs", "errors to trigger flood protection")),
    (("global", "TZ environment variable"), ("environment variables", "TZ")),
    (("plugins", "PATH environment variable"), ("environment variables", "PATH")),
    (("plugins", "PYTHONPATH environment variable"), ("environment variables", "PYTHONPATH")),
    (("statsd", "enabled"), ("plugins", "statsd")),
    (("global", "memory mode"), ("db", "db")),
    (("db", "mode"), ("db", "db")),
    (("global", "history"), ("db", "retention")),
    (("global", "update every"), ("db", "update every")),
    (("global", "page cache size"), ("db", "dbengine page cache size")),
    (("db", "dbengine page cache size MB"), ("db", "dbengine page cache size")),
    (("db", "dbengine extent cache size MB"), ("db", "dbengine extent cache size")),
    (("db", "page cache size"), ("db", "dbengine page cache size MB")),
    (("global", "memory deduplication (ksm)"), ("db", "memory deduplication (ksm)")),
    (("global", "dbengine page fetch timeout"), ("db", "dbengine page fetch timeout secs")),
    (("global", "dbengine page fetch retries"), ("db", "dbengine page fetch retries")),
    (("global", "dbengine extent pages"), ("db", "dbengine pages per extent")),
    (("global", "cleanup obsolete charts after seconds"), ("db", "cleanup obsolete charts after")),
    (("db", "cleanup obsolete charts after secs"), ("db", "cleanup obsolete charts after")),
    (("global", "gap when lost iterations above"), ("db", "gap when lost iterations above")),
    (("global", "cleanup orphan hosts after seconds"), ("db", "cleanup orphan hosts after")),
    (("db", "cleanup orphan hosts after secs"), ("db", "cleanup orphan hosts after")),
    (("db", "cleanup ephemeral hosts after secs"), ("db", "cleanup ephemeral hosts after")),
    (("db", "seconds to replicate"), ("db", "replication period")),
    (("db", "seconds per replication step"), ("db", "replication step")),
    (("global", "enable zero metrics"), ("db", "enable zero metrics")),
    (("cloud", "query thread count"), ("cloud", "query threads")),
    (("plugins", "netdata monitoring"), ("plugins", "netdata pulse")),
    (("plugins", "netdata telemetry"), ("plugins", "netdata pulse")),
    (("plugins", "netdata monitoring extended"), ("pulse", "extended")),
    (("telemetry", "extended telemetry"), ("pulse", "extended")),
    (("global statistics", "update every"), ("pulse", "update every")),
    (("telemetry", "update every"), ("pulse", "update every")),
];

/// The disk space settings of agents that had one database for all tiers.
#[rustfmt::skip]
const OLD_DISK_SPACE: &[Move] = &[
    (("global", "dbengine disk space"), ("db", "dbengine tier 0 retention size")),
    (("global", "dbengine multihost disk space"), ("db", "dbengine tier 0 retention size")),
    (("db", "dbengine disk space MB"), ("db", "dbengine tier 0 retention size")),
];

#[rustfmt::skip]
const LATE_MOVES: &[Move] = &[
    (("logs", "error"), ("logs", "daemon")),
    (("logs", "severity level"), ("logs", "level")),
    (("logs", "errors to trigger flood protection"), ("logs", "logs to trigger flood protection")),
    (("logs", "errors flood protection period"), ("logs", "logs flood protection period")),
    (("health", "is ephemeral"), ("global", "is ephemeral node")),
    (("health", "has unstable connection"), ("global", "has unstable connection")),
    (("health", "run at least every seconds"), ("health", "run at least every")),
    (("health", "postpone alarms during hibernation for seconds"), ("health", "postpone alarms during hibernation for")),
    (("health", "health log history"), ("health", "health log retention")),
    (("registry", "registry expire idle persons days"), ("registry", "registry expire idle persons")),
    (("web", "disconnect idle clients after seconds"), ("web", "disconnect idle clients after")),
    (("web", "accept a streaming request every seconds"), ("web", "accept a streaming request every")),
    (("statsd", "set charts as obsolete after secs"), ("statsd", "set charts as obsolete after")),
    (("statsd", "disconnect idle tcp clients after seconds"), ("statsd", "disconnect idle tcp clients after")),
    (("plugin:idlejitter", "loop time in ms"), ("plugin:idlejitter", "loop time")),
    (("plugin:proc:/sys/class/infiniband", "refresh ports state every seconds"), ("plugin:proc:/sys/class/infiniband", "refresh ports state every")),
];

fn run(config: &Config, moves: &[Move]) -> bool {
    moves
        .iter()
        .fold(false, |any, &(from, to)| config.move_option(from, to) | any)
}

/// Moves the old options of a loaded netdata.conf. True when it had an old disk space setting, which keeps the
/// time limits of the database tiers off unless the file sets them (see `settings::db::dbengine` of the daemon).
pub fn apply(config: &Config) -> bool {
    run(config, MOVES);
    let mut legacy_disk_space = run(config, OLD_DISK_SPACE);

    let db = |from: &str, to: &str| config.move_option(("db", from), ("db", to));
    for tier in 0..STORAGE_TIERS {
        db(
            &format!("dbengine tier {tier} retention days"),
            &format!("dbengine tier {tier} retention time"),
        );
        let size = format!("dbengine tier {tier} retention size");
        let multihost = match tier {
            0 => "dbengine multihost disk space MB".to_string(),
            _ => format!("dbengine tier {tier} multihost disk space MB"),
        };
        for old in [multihost, format!("dbengine tier {tier} disk space MB")] {
            legacy_disk_space |= db(&old, &size) && tier == 0;
        }
    }

    run(config, LATE_MOVES);
    legacy_disk_space
}
