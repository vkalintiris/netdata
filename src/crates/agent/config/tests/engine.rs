// SPDX-License-Identifier: GPL-3.0-or-later
//! The ini engine on files: loading, reloading, typed values, the connectors of exporting.conf, stream.conf.

use std::fs;
use std::path::PathBuf;

use nd_config::{Config, NetdataConf, OnDemand, parse_boolean, paths};

/// A directory of its own, removed when dropped.
struct Dir(PathBuf);

impl Dir {
    fn new(name: &str) -> Self {
        let path = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(name);
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    fn file(&self, name: &str, contents: &str) -> PathBuf {
        let path = self.0.join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, contents).unwrap();
        path
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn reading_and_reloading() {
    let dir = Dir::new("reload");
    let file = dir.file("a.conf", "[s]\r\n  a = 1\n b=two = 2 \n[t]\n c = 3\n");
    let config = Config::new();
    assert!(!config.load(&dir.0.join("missing.conf"), false));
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
    let dir = Dir::new("typed");
    let file = dir.file(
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
        assert_eq!(parse_boolean(value), expected, "{value}");
    }

    config.set_default("s", "double", "9");
    config.set_default("s", "new", "9");
    assert_eq!(config.lookup("s", "double").as_deref(), Some("2.5"));
    assert_eq!(config.lookup("s", "new").as_deref(), Some("9"));
}

#[test]
fn exporting_connectors() {
    let dir = Dir::new("exporting");
    let file = dir.file(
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
    let dir = Dir::new("stream");
    let file = dir.file(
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
fn user_files_replace_stock_files() {
    let dir = Dir::new("walk");
    for name in [
        "user/a.conf",
        "user/sub/b.conf",
        "stock/a.conf",
        "stock/c.conf",
        "stock/sub/b.conf",
        "stock/x.txt",
    ] {
        dir.file(name, "");
    }
    let mut seen = Vec::new();
    paths::walk_config_dirs(
        &dir.0.join("user"),
        &dir.0.join("stock"),
        &mut |file, stock| {
            seen.push((
                file.strip_prefix(&dir.0).unwrap().display().to_string(),
                stock,
            ));
        },
    );
    assert_eq!(
        seen,
        [
            ("user/a.conf".to_string(), false),
            ("user/sub/b.conf".to_string(), false),
            ("stock/c.conf".to_string(), true),
        ]
    );
}

#[test]
fn netdata_conf_falls_back_to_stock() {
    let dir = Dir::new("fallback");
    dir.file("stock/netdata.conf", "[s]\n a = stock\n");
    let facts = nd_config::Facts {
        paths: nd_config::BuildPaths {
            config: dir.0.join("user"),
            stock_config: dir.0.join("stock"),
            stock_data: dir.0.clone(),
            log: dir.0.clone(),
            web: dir.0.clone(),
            cache: dir.0.clone(),
            varlib: dir.0.clone(),
            plugins: dir.0.clone(),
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
    dir.file("user/netdata.conf", "[s]\n a = user\n");
    assert!(startup.files.reload_section(&config, "s"));
    fs::remove_file(dir.0.join("user/netdata.conf")).unwrap();
    assert!(!startup.files.reload_section(&config, "s"));
    assert_eq!(config.lookup("s", "a").as_deref(), Some("user"));
}
