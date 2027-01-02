// SPDX-License-Identifier: GPL-3.0-or-later

use super::*;

fn parse(source: Source, setting: &str) -> (SourceConfig, Vec<String>) {
    let mut settings = Settings::defaults("/l", false, None);
    match source {
        Source::Access => settings.access = setting.to_owned(),
        Source::Aclk => settings.aclk = setting.to_owned(),
        Source::Collector => settings.collector = setting.to_owned(),
        Source::Daemon => settings.daemon = setting.to_owned(),
        Source::Health => settings.health = setting.to_owned(),
    }
    let (config, errors) = Config::parse(&settings);
    (config.source(source).clone(), errors)
}

#[test]
fn a_setting_names_its_output() {
    let file = |p: &str| Output::File(PathBuf::from(p));
    let service = |name| Output::Service(Service::from_name(name).unwrap());
    for (setting, output) in [
        ("", Output::Off),
        ("none", Output::Off),
        ("off", Output::Off),
        ("json@off", Output::Off),
        ("journal", service("journal")),
        ("syslog", service("syslog")),
        ("stderr", Output::Stderr),
        ("stdout", Output::Stdout),
        ("system", Output::Stdout),
        ("/dev/null", file("/dev/null")),
        ("/var/log/x.log", file("/var/log/x.log")),
        // the last '@' splits
        ("json,level=err@/a@b", file("b")),
        (r"json@D:\logs\x.log", file(r"D:\logs\x.log")),
    ] {
        assert_eq!(parse(Source::Daemon, setting).0.output, output, "{setting}");
    }
    assert_eq!(parse(Source::Collector, "system").0.output, Output::Stderr);
}

#[test]
fn the_options_before_the_output_are_read() {
    let (c, e) = parse(Source::Daemon, "json,level=warn,protection=5/2m@stderr");
    assert_eq!((c.format, c.level), (Format::Json, Priority::Warning));
    assert_eq!(
        c.flood,
        Some(FloodLimit {
            logs: 5,
            period: 120
        })
    );
    assert!(e.is_empty());

    let (c, _) = parse(Source::Daemon, "protection=7@stderr");
    assert_eq!(
        c.flood,
        Some(FloodLimit {
            logs: 7,
            period: 60
        })
    );
    assert_eq!(parse(Source::Daemon, "protection=off@stderr").0.flood, None);
    // no protection for the other sources, whatever they ask
    assert_eq!(parse(Source::Health, "protection=7@stderr").0.flood, None);

    // the message of the C daemon for this setting
    let (c, e) = parse(Source::Collector, "foo,level=xx@stderr");
    assert_eq!(c.level, Priority::Info);
    assert_eq!(
        e,
        [
            "Error while parsing configuration of log source 'collector'. In config 'foo,level=xx@stderr', \
             'foo' is not understood."
        ]
    );
    let (c, e) = parse(Source::Daemon, "protection=3/x@stderr");
    assert_eq!(
        c.flood,
        Some(FloodLimit {
            logs: 3,
            period: 60
        })
    );
    assert_eq!(e, ["Error while parsing period 'x'"]);
}

#[test]
fn the_level_of_the_section_applies_to_every_source() {
    let mut settings = Settings::defaults("/l", false, Some("warn"));
    assert_eq!(settings.level, "warning");
    settings.access = "level=debug@stdout".to_owned();
    let (config, _) = Config::parse(&settings);
    assert_eq!(config.source(Source::Health).level, Priority::Warning);
    assert_eq!(config.source(Source::Access).level, Priority::Debug);
}

#[cfg(unix)]
#[test]
fn defaults_follow_the_journal() {
    let s = Settings::defaults("/l", true, None);
    assert_eq!(
        [s.daemon, s.collector, s.health],
        ["journal", "journal", "journal"].map(String::from)
    );
    assert_eq!(s.access, "/l/access.log");
    let s = Settings::defaults("/l", false, None);
    assert_eq!(s.daemon, "/l/daemon.log");
}

#[cfg(windows)]
#[test]
fn everything_goes_to_the_event_log() {
    let s = Settings::defaults(r"C:\l", false, None);
    for output in [s.daemon, s.collector, s.access, s.health, s.aclk] {
        assert_eq!(output, "etw");
    }
    let of_plugin = |method: Option<&str>| {
        let method = method.map(str::to_owned);
        let variable = |name: &str| (name == "NETDATA_LOG_METHOD").then(|| method.clone())?;
        Settings::of_plugin(variable, false).collector
    };
    assert_eq!(of_plugin(None), "etw");
    assert_eq!(of_plugin(Some("stderr")), "stderr");
    assert_eq!(of_plugin(Some("other")), "stderr");
    for setting in ["etw", "wel", "etw@wel", "json@etw"] {
        let (config, errors) = parse(Source::Access, setting);
        assert_eq!(config.output, Output::Service(Service::EventLog));
        assert!(errors.is_empty(), "{errors:?}");
    }
}

#[test]
fn facilities_are_known_by_name() {
    for (name, code) in [
        ("kern", 0),
        ("daemon", 3),
        ("authpriv", 10),
        ("ftp", 11),
        ("local0", 16),
        ("local7", 23),
    ] {
        let f = Facility::from_name(name);
        assert_eq!((f.code(), f.name()), (code, name));
    }
    for (name, _) in system::SYSLOG_FACILITIES {
        let facility = Facility::from_name(name);
        assert_eq!(Facility::from_name(facility.name()), facility);
    }
    #[cfg(target_os = "linux")]
    assert_eq!(Facility::from_name("security").name(), "auth");
    assert_eq!(Facility::from_name("x").name(), "daemon");
}
