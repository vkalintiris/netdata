// SPDX-License-Identifier: GPL-3.0-or-later
//! The generated netdata.conf against the one of the C daemon: the same options, values, defaults and notes.
//!
//! `netdata_conf/<case>.expected.conf` is what a C daemon of branch `sjr-health` at 5e09cda807 served at
//! `/netdata.conf` when started with `netdata_conf/<case>.conf` (none for `nofile`) as its netdata.conf, not as root,
//! on a machine with 16 processors and the memory below. Paths and the user name are replaced, and of the sections
//! that other crates own only the migrated options are kept.

// the stored files are those of Linux, whose plugins and collectors differ
#![cfg(target_os = "linux")]

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use nd_base::DbMode;
use nd_config::sections::{global as host_options, logs};
use nd_config::{BuildPaths, Config, Facts, HostFs, Memory, NetdataConf};
use netdatad::settings::{cloud, db, global, plugins, pulse, web};

const OWNED: [&str; 10] = [
    "global",
    "db",
    "directories",
    "logs",
    "cloud",
    "web",
    "pulse",
    "plugins",
    "registry",
    "host labels",
];

/// Options of the owned sections that other parts of the daemon read.
const FOREIGN: &[(&str, &str)] = &[
    (
        "global",
        "timezone|crash reports|OOM score|process scheduling policy|is ephemeral node|has unstable connection",
    ),
    (
        "db",
        "enable replication|replication period|replication step|replication threads|replication prefetch|\
         extreme cardinality protection|extreme cardinality keep instances|extreme cardinality min ephemerality",
    ),
    (
        "directories",
        "registry|home|stock health config|health config|alerts config|stock alerts config",
    ),
    ("cloud", "proxy"),
    (
        "web",
        "ses max tg_des_window|des max tg_des_window|bearer token protection|ssl skip certificate verification|\
         web server max sockets",
    ),
    (
        "registry",
        "enabled|registry db file|registry log file|registry save db every new entries|\
         registry expire idle persons|registry domain|registry to announce|registry hostname|\
         verify browser cookies support|enable cookies SameSite and Secure|max URL length|max URL name length|\
         netdata management api key file",
    ),
    (
        "plugins",
        "enable running new plugins|check for new plugins every|slabinfo|otelcol|statsd|freeipmi|ipmi|perf|\
         systemd-units|debugfs|apps|dem|network-viewer|scripts.d|ha|wmi",
    ),
];

fn foreign(section: &str, name: &str) -> bool {
    FOREIGN
        .iter()
        .any(|(s, names)| *s == section && names.split('|').any(|n| n == name))
}

#[derive(Debug, Default, PartialEq)]
struct Line {
    value: String,
    /// Written as a comment: the default is in use.
    is_default: bool,
    notes: BTreeSet<String>,
}

type Parsed = BTreeMap<(String, String), Line>;

fn parse(text: &str) -> Parsed {
    let mut parsed = Parsed::new();
    let mut section = String::new();
    let mut notes = BTreeSet::new();
    for line in text.lines() {
        if let Some(name) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            section = name.to_string();
        } else if let Some(note) = line.strip_prefix("\t#| ") {
            if !note.starts_with(">>>") {
                notes.insert(note.to_string());
            }
        } else if let Some(line) = line.strip_prefix('\t') {
            let (is_default, line) = match line.strip_prefix("# ") {
                Some(rest) => (true, rest),
                None => (false, line),
            };
            let (name, value) = line.split_once(" = ").expect("an option line");
            parsed.insert(
                (section.clone(), name.to_string()),
                Line {
                    value: value.to_string(),
                    is_default,
                    notes: std::mem::take(&mut notes),
                },
            );
        }
    }
    parsed
}

fn facts() -> Facts {
    let path = |p: &str| PathBuf::from(format!("/opt/nd/{p}"));
    Facts {
        paths: BuildPaths {
            config: path("etc/netdata"),
            stock_config: path("usr/lib/netdata/conf.d"),
            stock_data: path("usr/share/netdata"),
            log: path("var/log/netdata"),
            web: path("usr/share/netdata/web"),
            cache: path("var/cache/netdata"),
            varlib: path("var/lib/netdata"),
            plugins: path("usr/libexec/netdata/plugins.d"),
        },
        system_cpus: 16,
        cpuset_cpus: Some(16),
        memory: Some(Memory {
            total: 67_432_255_488,
            available: 66_000_000_000,
        }),
        default_stack_size: 8 * 1024 * 1024,
        is_root: false,
        username: "user".into(),
        hostname: "nd-fixture".into(),
        log_level_env: None,
        stderr_is_journal: false,
        stream_parent: false,
        stream_child: false,
    }
}

struct NoHost;

impl HostFs for NoHost {
    fn hostname_under(&self, _: &str) -> Result<Option<String>, String> {
        Err("no host".into())
    }
}

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/netdata_conf")
        .join(name)
}

/// The reads of a daemon that starts, in the order of C.
fn start(case: &str, elsewhere: &[(String, String)]) -> String {
    let (config, facts) = (Config::new(), facts());
    let file = fixture(&format!("{case}.conf"));
    let startup = NetdataConf::load(&config, &facts, Some(&file), false);
    logs::load(&config, &facts, &startup.directories.log);
    cloud::license_manager_only(&config);
    global::detect(&config, &facts);
    host_options::host(&config, &facts, &NoHost);
    let profile = global::detect(&config, &facts);
    let defaults = profile.defaults();
    global::malloc(&config, &facts, profile);
    let database = db::load(&config, &defaults);
    pulse::extended(&config);
    let plugins = plugins::load(&config);
    web::security(&config, &startup.directories.config);
    web::mode(&config);
    web::listen(&config);
    if database.mode == DbMode::DbEngine {
        db::dbengine(
            &config,
            &facts,
            &defaults,
            database.update_every,
            &startup.directories.cache,
            startup.legacy_disk_space,
        );
    }
    cloud::query_threads(&config, profile, &startup.threads);
    web::load(&config);
    web::query_threads(&config, profile, startup.threads.cpus);
    if plugins.pulse {
        pulse::update_every(&config, database.update_every);
    }
    for (section, name) in elsewhere {
        config.lookup(section, name);
    }
    config.generate(true)
}

/// Where the two differ on purpose.
fn intended(case: &str, section: &str, name: &str) -> bool {
    matches!(
        (case, section, name),
        // C keeps the text it could not read; we write the default over it
        ("mixed", "logs", "logs to trigger flood protection")
            // C keeps the sign of a negative duration and uses its absolute value
            | ("mixed", "web", "accept a streaming request every")
    )
}

fn check(case: &str) {
    let c = std::fs::read_to_string(fixture(&format!("{case}.expected.conf"))).unwrap();
    let c = parse(&c);
    // the migrated options that other crates read
    let elsewhere: Vec<_> = c
        .keys()
        .filter(|(section, _)| !OWNED.contains(&section.as_str()))
        .cloned()
        .collect();
    let ours = parse(&start(case, &elsewhere));

    let mut differences = Vec::new();
    for (key, expected) in &c {
        let (section, name) = (key.0.as_str(), key.1.as_str());
        // by default ours has one arena for each thread that works, see `settings::global::malloc`
        let own_default = name == "glibc malloc arena max for netdata" && expected.is_default;
        if intended(case, section, name) || foreign(section, name) || own_default {
            continue;
        }
        let actual = ours.get(key);
        let same = if (section, name) == ("web", "default port") {
            // C does not show the default of this one
            actual.is_some_and(|a| a.value == expected.value)
        } else if OWNED.contains(&section) {
            actual == Some(expected)
        } else {
            // a move into a section of another crate: what that crate does with it is not ours
            // without the old value, which only a typed read shows
            let moved = |o: &Line| {
                let note = o.notes.iter().find(|n| n.starts_with("migrated"))?;
                Some(note.split(" = ").next().unwrap_or(note).to_string())
            };
            actual.is_some_and(|a| moved(a) == moved(expected))
        };
        if !same {
            differences.push(format!("{key:?}\n  C:    {expected:?}\n  ours: {actual:?}"));
        }
    }
    for (key, actual) in &ours {
        if OWNED.contains(&key.0.as_str()) && !c.contains_key(key) {
            differences.push(format!("{key:?}\n  only ours: {actual:?}"));
        }
    }
    assert!(differences.is_empty(), "{}", differences.join("\n"));
}

#[test]
fn defaults_without_a_file() {
    check("nofile");
}

#[test]
fn old_option_names() {
    check("legacy");
}

#[test]
fn unused_reformatted_invalid_and_duplicate_values() {
    check("mixed");
}

#[test]
fn dbengine_settings() {
    check("dbengine");
}
