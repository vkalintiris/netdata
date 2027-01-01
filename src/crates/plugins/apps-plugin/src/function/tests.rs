// SPDX-License-Identifier: GPL-3.0-or-later
use std::path::Path;

use app_groups::AppGroups;
use serde_json::Value;

use super::*;
use crate::{
    names::TargetNames,
    options::Settings,
    system::{Known, fake::Fake},
};

fn accounting(settings: Settings) -> Accounting<Fake> {
    let mut system = Fake::default();
    system.start(1, 0, "init");
    // nobody has such an id
    system.start(5, 1, "web").status.user = 3_999_999_999;
    system.start(6, 5, "worker").command_line = "worker --secret".into();
    let groups = AppGroups::parse("site: web");
    let names = TargetNames::new(Path::new("/nowhere"));
    let mut accounting = Accounting::new(system, groups, names, settings, 2);
    accounting.update().unwrap();
    accounting
}

fn ask(accounting: &mut Accounting<Fake>, words: &[&str]) -> Value {
    let answer = answer(&Call::of(NAME, words, None), accounting);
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
        let table = ask(&mut accounting(settings), &[]);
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
fn columns_are_only_of_what_the_system_tells() {
    let keys = |known| {
        let has = Has {
            known,
            arguments: false,
            total_memory: true,
            proportion: false,
        };
        let columns = columns::shown(&has);
        columns.iter().map(|column| column.key).collect::<Vec<_>>()
    };
    let all = keys(Known::ALL);
    let less = keys(Known {
        guests: false,
        switches: false,
        involuntary_switches: false,
        shared_memory: false,
        swap: false,
        physical_io: false,
        io_calls: false,
        cgroups: false,
        ..Known::ALL
    });
    let missing: Vec<_> = all.iter().filter(|key| !less.contains(key)).collect();
    let (cgroups, others) = missing.split_at(14);
    assert!(cgroups.contains(&&"CgroupPath") && cgroups.contains(&&"ActorType"));
    #[rustfmt::skip]
    let expected = [
        "GuestCPU", "CGuestCPU", "vCtxSwitch", "iCtxSwitch", "Shared", "Swap", "PReads", "PWrites", "ROps", "WOps",
    ];
    assert!(others.iter().copied().eq(&expected), "{others:?}");
    // none is there twice
    for keys in [all, less] {
        let mut once = keys.clone();
        once.sort_unstable();
        once.dedup();
        assert_eq!(once.len(), keys.len());
    }
}

/// The columns, charts and groups that C has on Windows, in its order.
#[test]
fn windows_has_columns_of_its_own() {
    let known = Known::WINDOWS;
    let columns = columns::shown(&Has {
        known,
        arguments: true,
        total_memory: true,
        proportion: false,
    });
    let keys: Vec<_> = columns.iter().map(|column| column.key).collect();
    #[rustfmt::skip]
    let expected = [
        "PID", "Cmd", "Name", "CmdLine", "PPID", "Category", "User", "CPU", "UserCPU", "SysCPU", "Memory", "Resident",
        "Virtual", "Swap", "LReads", "LWrites", "ROps", "WOps", "MinFlt", "Handles", "Processes", "Threads", "Uptime",
    ];
    assert_eq!(keys, expected);

    let mut json = JsonWriter::new(JsonOptions::MINIFY);
    write_charts(&mut json, &columns);
    let text = String::from_utf8(finalize_with_expiry(json, 0)).unwrap();
    assert!(text.contains(r#""Handles":{"name":"Handles""#), "{text}");
    for absent in ["\"Group\"", "FDs", "CPUCtxSwitches", "MajFlt"] {
        assert!(!text.contains(absent), "{absent}");
    }
    assert!(!filter::help(&known).contains("gid") && filter::help(&Known::ALL).contains("gid"));
    assert!(filter::list(&known).ends_with("process:NAME, pid:NUMBER"));
}

/// The columns that C has on macOS, without those that are always zero there.
#[cfg(target_os = "macos")]
#[test]
fn macos_has_the_columns_that_it_can_fill() {
    let has = Has {
        known: crate::system::Host::KNOWN,
        arguments: true,
        total_memory: true,
        proportion: false,
    };
    let keys: Vec<_> = columns::shown(&has).iter().map(|one| one.key).collect();
    #[rustfmt::skip]
    let expected = [
        "PID", "Cmd", "CmdLine", "PPID", "Category", "User", "Uid", "Group", "Gid", "CPU", "UserCPU", "SysCPU", "CUserCPU",
        "CSysCPU", "vCtxSwitch", "Memory", "Resident", "Virtual", "LReads", "LWrites", "MinFlt", "MajFlt", "CMajFlt",
        "TMajFlt", "FDs", "Files", "Pipes", "Sockets", "iNotiFDs", "EventFDs", "TimerFDs", "SigFDs", "EvPollFDs",
        "OtherFDs", "Processes", "Threads", "Uptime",
    ];
    assert_eq!(keys, expected);
}

#[test]
fn rows_show_processes() {
    let table = ask(&mut accounting(Settings::DEFAULT), &[]);
    assert_eq!(cells(&table, "PID"), [1, 5, 6]);
    assert_eq!(cells(&table, "PPID"), [0, 1, 5]);
    assert_eq!(cells(&table, "Category"), ["init", "site", "site"]);
    assert_eq!(cells(&table, "CmdLine"), ["init", "web", "worker --secret"]);
    assert_eq!(cells(&table, "User")[1], "3999999999");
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
    let mut accounting = accounting(Settings::DEFAULT);
    let mut ids = |words: &[&str]| cells(&ask(&mut accounting, words), "PID");
    assert_eq!(ids(&["category:site"]), [5, 6]);
    assert_eq!(ids(&["category:site", "user:3999999999"]), [5]);
    assert_eq!(ids(&["pid:5"]), [5, 6]);
    assert_eq!(ids(&["process:init"]), [1, 5]);
    assert_eq!(ids(&["uid:0", "something", "after:5"]), [1, 6]);
}

#[test]
fn the_first_of_a_filter_counts() {
    let mut accounting = accounting(Settings::DEFAULT);
    let mut ids = |words: &[&str]| cells(&ask(&mut accounting, words), "PID");
    assert_eq!(ids(&["pid:6", "pid:1", "pid:x"]), [6]);
    assert_eq!(ids(&["user:3999999999", "user:none"]), [5]);
    assert_eq!(ids(&["process:worker", "process:init"]), [6]);
}

// users have other numbers on Windows, and no groups
#[cfg(unix)]
#[test]
fn users_without_charts_are_in_the_table() {
    let mut accounting = accounting(Settings {
        users: false,
        user_groups: false,
        ..Settings::DEFAULT
    });
    let group = {
        let table = ask(&mut accounting, &["user:3999999999"]);
        assert_eq!(cells(&table, "PID"), [5]);
        assert_eq!(cells(&table, "User"), ["3999999999"]);
        cells(&table, "Group")[0].as_str().unwrap().to_string()
    };
    assert_ne!(group, "-");
    let table = ask(&mut accounting, &[&format!("group:{group}")]);
    assert_eq!(cells(&table, "PID"), [1, 5, 6]);
}

#[test]
fn wrong_filters_are_refused() {
    let mut accounting = accounting(Settings::DEFAULT);
    for word in ["category:none", "user:none", "group:none", "pid:x"] {
        assert_eq!(
            answer(&Call::of(NAME, &[word], None), &mut accounting).status,
            400
        );
    }
}

#[test]
fn arguments_are_for_those_who_may_see_the_configuration() {
    let mut call = Call::of(NAME, &[], None);
    call.access = HttpAccess::SIGNED_ID | HttpAccess::SAME_SPACE | HttpAccess::SENSITIVE_DATA;
    let mut accounting = accounting(Settings::DEFAULT);
    let has_secret = |accounting: &mut Accounting<Fake>| {
        let body = answer(&call, accounting).body;
        String::from_utf8(body).unwrap().contains("--secret")
    };
    assert!(!has_secret(&mut accounting));
    accounting.settings.show_arguments = true;
    assert!(has_secret(&mut accounting));
}

#[test]
fn long_arguments_are_cut() {
    let mut accounting = accounting(Settings::DEFAULT);
    // no character is cut into two
    let line = format!("worker {}", "\u{e9}".repeat(ARGUMENTS_MAX));
    accounting.system.start(6, 5, "worker").command_line = line;
    accounting.system.at(6).started = 9;
    accounting.update().unwrap();
    let lines = cells(&ask(&mut accounting, &[]), "CmdLine");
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
    let mut accounting = accounting(Settings::DEFAULT);
    accounting.system.start(6, 5, "worker").command_line = "x".repeat(3000);
    accounting.system.at(6).started = 9;
    accounting.update().unwrap();
    let call = Call::of(NAME, &[], None);
    let whole = answer(&call, &mut accounting).body.len();

    let short = answer_within(&call, &mut accounting, 2500);
    assert_eq!(short.status, 200);
    assert!(short.body.len() < whole - 2000);
    let table = serde_json::from_slice(&short.body).unwrap();
    assert_eq!(cells(&table, "PID"), [1, 5, 6]);
    assert_eq!(cells(&table, "CmdLine")[1], "web");

    let none = answer_within(&call, &mut accounting, 100);
    assert_eq!(none.status, 413);
    assert!(
        String::from_utf8(none.body)
            .unwrap()
            .contains("category:NAME")
    );
}

#[test]
fn descriptions_have_no_rows() {
    let mut accounting = accounting(Settings::DEFAULT);
    assert_eq!(ask(&mut accounting, &["info"]).get("data"), None);
    let help = answer(&Call::of(NAME, &["help"], None), &mut accounting);
    assert_eq!(help.format, "text/plain");
}

#[test]
fn the_tree_shows_targets() {
    let text = crate::print::tree(&accounting(Settings::DEFAULT));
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
