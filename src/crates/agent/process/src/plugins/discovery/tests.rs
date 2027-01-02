// SPDX-License-Identifier: GPL-3.0-or-later
//! The IPMI cases are those of `pluginsd_ipmi_unittest()`.

use std::os::unix::fs::PermissionsExt as _;

use super::*;

#[test]
fn the_suffix_makes_a_file_a_plugin_and_is_not_in_its_name() {
    for (file, name) in [
        ("go.d.plugin", Some("go.d")),
        ("a_plugin", Some("a")),
        ("a-plugin", Some("a")),
        (".plugin", None),
        ("plugin", None),
        ("a.plugin.bak", None),
    ] {
        assert_eq!(plugin_name(file), name, "{file}");
    }
}

#[test]
fn the_suffixes_on_windows_are_those_of_programs_and_scripts() {
    for (file, name) in [
        ("go.d.plugin.exe", Some("go.d")),
        ("a_plugin.exe", Some("a")),
        ("a-plugin.exe", Some("a")),
        ("charts.d.plugin", Some("charts.d")),
        ("mine.plugin.ps1", Some("mine")),
        ("mine.plugin.bat", Some("mine")),
        ("mine.plugin.cmd", Some("mine")),
        ("helper.ps1", None),
        ("a_plugin", None),
        (".plugin.exe", None),
        ("nd-run.exe", None),
    ] {
        assert_eq!(
            name_before(crate::rules::PLUGIN_SUFFIXES, file),
            name,
            "{file}"
        );
    }
}

type Value = Option<&'static str>;

struct Config(Value, Value, Value);

impl PluginConfig for Config {
    fn exists(&self, _: &str, name: &str) -> bool {
        match name {
            "ipmi" => self.0.is_some(),
            "freeipmi" => self.1.is_some(),
            _ => self.2.is_some(),
        }
    }
    fn boolean(&self, _: &str, name: &str, default: bool) -> bool {
        let value = if name == "ipmi" { self.0 } else { self.1 };
        value.map_or(default, |v| v == "yes")
    }
    fn seconds(&self, _: &str, _: &str, default: u32) -> u32 {
        default
    }
    fn text(&self, _: &str, _: &str, default: &str) -> String {
        self.2.unwrap_or(default).to_owned()
    }
}

#[test]
fn one_of_the_two_ipmi_plugins_runs_as_the_options_say() {
    let dir = tempfile::tempdir().unwrap();
    let other = dir.path().join("other");
    std::fs::create_dir(&other).unwrap();
    let legacy = dir.path().join("freeipmi.plugin");
    let modern = other.join("ipmi.plugin");
    for file in [&legacy, &modern] {
        std::fs::write(file, "").unwrap();
        std::fs::set_permissions(file, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    let both = [dir.path().to_owned(), other.clone()];
    let (yes, no, remote) = (Some("yes"), Some("no"), Some("hostname bmc.example"));
    for (go, c, options, default_run, expected) in [
        (None, None, None, true, Some(&modern)),
        (yes, yes, None, true, Some(&modern)),
        (None, no, None, true, None),
        (yes, no, None, true, Some(&modern)),
        (no, yes, None, true, Some(&legacy)),
        (no, no, None, true, None),
        (None, None, remote, true, Some(&legacy)),
        (None, no, Some("no-sel"), true, None),
        (yes, None, Some("no-sel"), true, Some(&modern)),
        (None, None, Some(" \t\r\n"), true, Some(&modern)),
        (None, None, None, false, None),
        (yes, None, None, false, Some(&modern)),
        (None, yes, None, false, Some(&legacy)),
    ] {
        let selected = select_ipmi(&Config(go, c, options), &both, default_run);
        assert_eq!(
            selected.as_ref(),
            expected,
            "{go:?} {c:?} {options:?} {default_run}"
        );
    }
    // a Go plugin that cannot be executed does not hide the C one
    std::fs::set_permissions(&modern, std::fs::Permissions::from_mode(0o600)).unwrap();
    assert_eq!(
        select_ipmi(&Config(None, None, None), &both, true).as_ref(),
        Some(&legacy)
    );
}
