// SPDX-License-Identifier: GPL-3.0-or-later
use std::path::Path;

use serde_json::Value;

use super::*;
use crate::{groups::Groups, names::Names, options::Settings, system::fake::Fake};

fn apps(settings: Settings) -> Apps<Fake> {
    let mut system = Fake::default();
    system.start(1, 0, "init");
    system.start(5, 1, "web").status.user = 77;
    system.start(6, 5, "worker").command_line = "worker --secret".into();
    let groups = Groups::parse("site: web");
    let names = Names::new(Path::new("/nowhere"));
    let mut apps = Apps::new(system, groups, names, settings, 2);
    apps.update().unwrap();
    apps
}

fn ask(apps: &mut Apps<Fake>, words: &[&str]) -> Value {
    let answer = answer(&Call::of(NAME, words, None), apps);
    assert_eq!(
        answer.status,
        200,
        "{}",
        String::from_utf8_lossy(&answer.body)
    );
    serde_json::from_slice(&answer.body).unwrap()
}

/// The cells of one column.
fn cells(table: &Value, column: &str) -> Vec<Value> {
    let index = table["columns"][column]["index"].as_u64().unwrap() as usize;
    let rows = table["data"].as_array().unwrap().iter();
    rows.map(|row| row[index].clone()).collect()
}

#[test]
fn every_column_has_a_cell_in_each_row() {
    for proportional in [0, 60] {
        let settings = Settings {
            proportional,
            ..Settings::DEFAULT
        };
        let table = ask(&mut apps(settings), &[]);
        let columns = table["columns"].as_object().unwrap();
        let rows = table["data"].as_array().unwrap();
        assert_eq!(rows.len(), 3);
        for row in rows {
            assert_eq!(row.as_array().unwrap().len(), columns.len());
        }
        // charts and groups are over columns that are there
        for of in ["charts", "group_by"] {
            for (_, one) in table[of].as_object().unwrap() {
                for column in one["columns"].as_array().unwrap() {
                    assert!(columns.contains_key(column.as_str().unwrap()), "{column}");
                }
            }
        }
    }
}

#[test]
fn rows_show_processes() {
    let table = ask(&mut apps(Settings::DEFAULT), &[]);
    assert_eq!(cells(&table, "PID"), [1, 5, 6]);
    assert_eq!(cells(&table, "PPID"), [0, 1, 5]);
    assert_eq!(cells(&table, "Category"), ["init", "site", "site"]);
    assert_eq!(cells(&table, "CmdLine"), ["init", "web", "worker --secret"]);
    assert_eq!(cells(&table, "User")[1], "77");
    assert_eq!(cells(&table, "CgroupPath")[0], Value::Null);
    assert_eq!(table["columns"]["PPID"]["pointer_to"], "PID");
    assert_eq!(table["update_every"], 2);
    let members: Vec<&String> = table.as_object().unwrap().keys().collect();
    for member in ["type", "default_sort_column", "default_charts", "expires"] {
        assert!(members.iter().any(|known| *known == member), "{member}");
    }
}

#[test]
fn filters_choose_processes() {
    let mut apps = apps(Settings::DEFAULT);
    let mut ids = |words: &[&str]| cells(&ask(&mut apps, words), "PID");
    assert_eq!(ids(&["category:site"]), [5, 6]);
    assert_eq!(ids(&["category:site", "user:77"]), [5]);
    assert_eq!(ids(&["pid:5"]), [5, 6]);
    assert_eq!(ids(&["process:init"]), [1, 5]);
    assert_eq!(ids(&["uid:0", "something", "after:5"]), [1, 6]);
}

#[test]
fn the_first_of_a_filter_counts() {
    let mut apps = apps(Settings::DEFAULT);
    let mut ids = |words: &[&str]| cells(&ask(&mut apps, words), "PID");
    assert_eq!(ids(&["pid:6", "pid:1", "pid:x"]), [6]);
    assert_eq!(ids(&["user:77", "user:none"]), [5]);
    assert_eq!(ids(&["process:worker", "process:init"]), [6]);
}

#[test]
fn users_without_charts_are_in_the_table() {
    let mut apps = apps(Settings {
        users: false,
        user_groups: false,
        ..Settings::DEFAULT
    });
    let group = {
        let table = ask(&mut apps, &["user:77"]);
        assert_eq!(cells(&table, "PID"), [5]);
        assert_eq!(cells(&table, "User"), ["77"]);
        cells(&table, "Group")[0].as_str().unwrap().to_string()
    };
    assert_ne!(group, "-");
    let table = ask(&mut apps, &[&format!("group:{group}")]);
    assert_eq!(cells(&table, "PID"), [1, 5, 6]);
}

#[test]
fn wrong_filters_are_refused() {
    let mut apps = apps(Settings::DEFAULT);
    for word in ["category:none", "user:none", "group:none", "pid:x"] {
        assert_eq!(
            answer(&Call::of(NAME, &[word], None), &mut apps).status,
            400
        );
    }
}

#[test]
fn arguments_are_for_those_who_may_see_the_configuration() {
    let mut call = Call::of(NAME, &[], None);
    call.access = HttpAccess::SIGNED_ID | HttpAccess::SAME_SPACE | HttpAccess::SENSITIVE_DATA;
    let mut apps = apps(Settings::DEFAULT);
    let has_secret = |apps: &mut Apps<Fake>| {
        let body = answer(&call, apps).body;
        String::from_utf8(body).unwrap().contains("--secret")
    };
    assert!(!has_secret(&mut apps));
    apps.settings.show_arguments = true;
    assert!(has_secret(&mut apps));
}

#[test]
fn long_arguments_are_cut() {
    let mut apps = apps(Settings::DEFAULT);
    // no character is cut into two
    let line = format!("worker {}", "\u{e9}".repeat(ARGUMENTS_MAX));
    apps.system.start(6, 5, "worker").command_line = line;
    apps.system.at(6).started = 9;
    apps.update().unwrap();
    let lines = cells(&ask(&mut apps, &[]), "CmdLine");
    let shown = lines[2].as_str().unwrap();
    assert!(shown.ends_with("\u{e9}\u{2026}"));
    assert!(
        (ARGUMENTS_MAX..ARGUMENTS_MAX + 3).contains(&shown.len()),
        "{}",
        shown.len()
    );
}

#[test]
fn a_table_that_is_too_large_has_short_arguments_or_a_reason() {
    let mut apps = apps(Settings::DEFAULT);
    apps.system.start(6, 5, "worker").command_line = "x".repeat(3000);
    apps.system.at(6).started = 9;
    apps.update().unwrap();
    let call = Call::of(NAME, &[], None);
    let whole = answer(&call, &mut apps).body.len();

    let short = answer_within(&call, &mut apps, 2500);
    assert_eq!(short.status, 200);
    assert!(short.body.len() < whole - 2000);
    let table = serde_json::from_slice(&short.body).unwrap();
    assert_eq!(cells(&table, "PID"), [1, 5, 6]);
    assert_eq!(cells(&table, "CmdLine")[1], "web");

    let none = answer_within(&call, &mut apps, 100);
    assert_eq!(none.status, 413);
    assert!(
        String::from_utf8(none.body)
            .unwrap()
            .contains("category:NAME")
    );
}

#[test]
fn descriptions_have_no_rows() {
    let mut apps = apps(Settings::DEFAULT);
    assert_eq!(ask(&mut apps, &["info"]).get("data"), None);
    let help = answer(&Call::of(NAME, &["help"], None), &mut apps);
    assert_eq!(help.format, "text/plain");
}

#[test]
fn the_tree_shows_targets() {
    let text = crate::print::tree(&apps(Settings::DEFAULT));
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(
        lines[0],
        "[1] orig: 'init' new: 'init' [target: init]: cmdline: init"
    );
    assert_eq!(
        lines[1],
        " \\_ [5] orig: 'web' new: 'web' [target: site]: cmdline: web"
    );
    assert!(
        lines[2].starts_with("     \\_ [6] orig: 'worker'"),
        "{}",
        lines[2]
    );
}
