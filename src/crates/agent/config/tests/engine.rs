// SPDX-License-Identifier: GPL-3.0-or-later
//! The ini engine on files: loading, reloading, typed values, the connectors of exporting.conf, stream.conf.
//! Options that moved are tested with the daemon: `netdatad/tests/fixtures/netdata_conf/legacy.conf`.

use std::fs;
use std::path::{Path, PathBuf};

use nd_config::{Config, NetdataConf, OnDemand};
use nd_text::option::boolean;

/// Writes a file below `dir` and gives its path.
fn file(dir: &Path, name: &str, contents: &str) -> PathBuf {
    nd_test::write_files(dir, &[(name, contents)]);
    dir.join(name)
}

#[test]
fn a_value_that_was_read_stays_when_the_file_is_loaded_again() {
    let dir = tempfile::tempdir().unwrap();
    let file = file(
        dir.path(),
        "a.conf",
        "[s]\r\n  a = 1\n b=two = 2 \n[t]\n c = 3\n",
    );
    let config = Config::new();
    assert!(!config.load(&dir.path().join("missing.conf"), false));
    assert!(config.load(&file, false));
    assert_eq!(config.get("s", "b", ""), "two = 2");

    fs::write(&file, "[s]\n a = 4\n[t]\n c = 5\n").unwrap();
    // a value that was read stays, the others follow the file
    assert!(config.load(&file, false));
    assert_eq!(config.get("s", "b", ""), "two = 2");
    assert_eq!(config.get("s", "a", ""), "4");

    fs::write(&file, "[s]\n d = 6\n[t]\n c = 7\n").unwrap();
    assert!(config.reload_section(&file, "s"));
    assert_eq!(config.lookup("s", "a"), None);
    assert_eq!(config.lookup("s", "d").as_deref(), Some("6"));
    assert_eq!(config.lookup("t", "c").as_deref(), Some("5"));
}

#[test]
fn typed_values() {
    let dir = tempfile::tempdir().unwrap();
    let file = file(
        dir.path(),
        "a.conf",
        "[s]\nhex = 0x10\ntrailing = 5 # five\nbad = x\ndouble = 2.5\nsize = 1.5GB\ndays = 2\n",
    );
    let config = Config::new();
    config.load(&file, false);
    assert_eq!(config.get_number("s", "hex", 0), 16);
    assert_eq!(config.get_number("s", "trailing", 0), 5);
    assert_eq!(config.get_number("s", "bad", 7), 7);
    assert_eq!(config.lookup("s", "bad").as_deref(), Some("7"));
    assert_eq!(config.get_double("s", "double", 1.0), 2.5);
    assert_eq!(config.get_size_mib("s", "size", 1), 1431); // GB is decimal
    assert_eq!(config.get_duration_days("s", "days", 0), 2 * 86400);
    assert_eq!(
        config.get_on_demand("s", "missing", OnDemand::Auto),
        OnDemand::Auto
    );
    for (value, expected) in [
        ("yes", true),
        ("On", true),
        ("auto", true),
        ("no", false),
        ("1", false),
    ] {
        assert_eq!(boolean(value), expected, "{value}");
    }

    config.set_default("s", "double", "9");
    config.set_default("s", "new", "9");
    assert_eq!(config.lookup("s", "double").as_deref(), Some("2.5"));
    assert_eq!(config.lookup("s", "new").as_deref(), Some("9"));
}

#[test]
fn values_of_the_command_line_are_respelled() {
    let config = Config::new();
    config.set_default("health", "run at least every", "60");
    assert_eq!(
        config.get_duration_seconds("health", "run at least every", 10),
        60
    );
    let text = config.generate(false);
    assert!(text.contains("reformatted from: 60\n"), "{text}");
    assert!(text.contains("run at least every = 1m\n"), "{text}");
}

#[test]
fn sections_of_exporting_conf_are_connectors() {
    let dir = tempfile::tempdir().unwrap();
    let file = file(
        dir.path(),
        "exporting.conf",
        "[exporting:global]\n enabled = yes\n\
         [graphite:one]\n destination = a\n\
         [json:http:two]\n destination = b\n\
         [graphite]\n destination = lost\n\
         [opentsdb:]\n destination = c\n\
         [nonsense:x]\n destination = lost\n",
    );
    let config = Config::new();
    assert!(config.load(&file, false));
    let instances: Vec<_> = config.connector_instances();
    let instances: Vec<(&str, &str)> = instances
        .iter()
        .map(|(c, i)| (c.as_str(), i.as_str()))
        .collect();
    assert_eq!(
        instances,
        [
            ("graphite", "one"),
            ("json:http", "two"),
            ("opentsdb", "instance_1")
        ]
    );
    assert_eq!(config.lookup("two", "destination").as_deref(), Some("b"));
}

#[test]
fn stream_conf_questions() {
    let dir = tempfile::tempdir().unwrap();
    let file = file(
        dir.path(),
        "stream.conf",
        "[stream]\n enabled = yes\n\
         [11111111-2222-3333-4444-555555555555]\n enabled = yes\n db = dbengine\n\
         [not-a-key]\n enabled = yes\n\
         [a-machine]\n type = machine\n enabled = yes\n",
    );
    let config = Config::new();
    assert!(config.load(&file, false));
    assert!(config.stream_has_api_enabled());
    assert!(config.stream_needs_dbengine());
    assert_eq!(config.stream_api_keys_not_uuid(), 1);
}

#[test]
fn netdata_conf_falls_back_to_stock() {
    let dir = tempfile::tempdir().unwrap();
    file(dir.path(), "stock/netdata.conf", "[s]\n a = stock\n");
    let facts = nd_config::Facts {
        paths: nd_config::BuildPaths {
            config: dir.path().join("user"),
            stock_config: dir.path().join("stock"),
            stock_data: dir.path().to_path_buf(),
            log: dir.path().to_path_buf(),
            web: dir.path().to_path_buf(),
            cache: dir.path().to_path_buf(),
            varlib: dir.path().to_path_buf(),
            plugins: dir.path().to_path_buf(),
        },
        system_cpus: 1,
        cpuset_cpus: None,
        memory: None,
        default_stack_size: 1 << 21,
        is_root: true,
        username: String::new(),
        hostname: "h".into(),
        log_level_env: None,
        stderr_is_journal: false,
        stream_parent: false,
        stream_child: false,
    };
    let config = Config::new();
    let startup = NetdataConf::load(&config, &facts, None, false);
    assert!(startup.loaded);
    assert_eq!(startup.run_as_user, "netdata");
    assert_eq!(config.lookup("s", "a").as_deref(), Some("stock"));

    // the stock file is used again only while there never was a user file
    assert!(startup.files.reload_section(&config, "s"));
    file(dir.path(), "user/netdata.conf", "[s]\n a = user\n");
    assert!(startup.files.reload_section(&config, "s"));
    fs::remove_file(dir.path().join("user/netdata.conf")).unwrap();
    assert!(!startup.files.reload_section(&config, "s"));
    assert_eq!(config.lookup("s", "a").as_deref(), Some("user"));
}
