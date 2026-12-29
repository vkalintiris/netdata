// SPDX-License-Identifier: GPL-3.0-or-later
//! Rust in the Agent calls C in one place: `src/sys` of this crate. This test finds the declarations elsewhere.
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
};

/// The functions without a fake: a named test runs them in the real Agent.
const TESTED_IN_AGENT: &[(&str, &[&str])] = &[
    // tests/health-engine, each scenario
    ("clock.rs", &["now_monotonic_usec", "now_realtime_usec"]),
    // tests/health-engine, the scenarios with Cloud, and one in which the computer sleeps
    (
        "cloud.rs",
        &[
            "aclk_add_alert_message",
            "aclk_online_for_alerts",
            "nd_agent_cloud_claim",
            "nd_agent_cloud_knows",
            "nd_agent_cloud_send",
            "nd_agent_cloud_waits_for_contexts",
            "schedule_node_state_update",
        ],
    ),
    // tests/health-engine, each scenario: charts that change, and the alerts that they get
    (
        "health.rs",
        &[
            "nd_agent_chart_health",
            "nd_agent_chart_note_new",
            "nd_agent_chart_set_health",
            "nd_agent_chart_take_changes",
            "nd_agent_host_entry_has_alerts",
            "nd_agent_host_health",
            "nd_agent_host_set_health",
        ],
    ),
    // tests/health-engine, what is sent to Cloud
    (
        "hosts.rs",
        &["nd_agent_host_is_archived", "nd_agent_host_timezone"],
    ),
    // tests/health-engine, test_messages.py
    ("log.rs", &["nd_agent_log"]),
    // tests/health-engine, each alert with a lookup
    (
        "lookup.rs",
        &[
            "nd_agent_chart_lookup",
            "onewayalloc_create",
            "onewayalloc_destroy",
        ],
    ),
    // tests/health-engine, the tests of alerts.d
    (
        "operations.rs",
        &[
            "nd_agent_operation_begin",
            "nd_agent_operation_end",
            "nd_agent_operation_stop",
        ],
    ),
    // tests/health-engine, the configuration page of both kinds
    (
        "page.rs",
        &[
            "dyncfg_exists",
            "nd_agent_page_can_store",
            "nd_agent_page_list",
            "nd_agent_page_reply",
            "nd_agent_page_show",
            "nd_agent_page_unlist",
        ],
    ),
    // tests/health-engine, the scripts of the messages
    (
        "processes.rs",
        &[
            "nd_agent_process_wait",
            "spawn_popen_kill",
            "spawn_popen_pid",
            "spawn_popen_run",
        ],
    ),
    // tests/health-engine: the player of the scenarios
    (
        "play.rs",
        &[
            "claim_id_set_str",
            "health_plugin_init",
            "health_plugin_reload",
            "metadata_scan_for_scenario",
            "metadata_sync_shutdown",
            "metadata_unittest_failed_transaction",
            "nd_agent_play_add_chart_label",
            "nd_agent_play_archive_host",
            "nd_agent_play_ask",
            "nd_agent_play_begin",
            "nd_agent_play_call_tool",
            "nd_agent_play_chart",
            "nd_agent_play_cloud_state",
            "nd_agent_play_collect",
            "nd_agent_play_connect",
            "nd_agent_play_copy_database",
            "nd_agent_play_crash",
            "nd_agent_play_delete_chart",
            "nd_agent_play_dimension",
            "nd_agent_play_dimension_texts",
            "nd_agent_play_disconnect",
            "nd_agent_play_end",
            "nd_agent_play_end_queries",
            "nd_agent_play_find_host",
            "nd_agent_play_finish",
            "nd_agent_play_free_charts",
            "nd_agent_play_from_cloud",
            "nd_agent_play_give_id",
            "nd_agent_play_is_pinned",
            "nd_agent_play_load_alerts_d",
            "nd_agent_play_load_archived_hosts",
            "nd_agent_play_open_database",
            "nd_agent_play_prepare",
            "nd_agent_play_query",
            "nd_agent_play_read_dimension",
            "nd_agent_play_remove_host",
            "nd_agent_play_retire_chart",
            "nd_agent_play_set_busy",
            "nd_agent_play_set_chart_labels",
            "nd_agent_play_set_clock_of_database",
            "nd_agent_play_set_host_labels",
            "nd_agent_play_set_loaded",
            "nd_agent_play_set_online",
            "nd_agent_play_set_timezone",
            "nd_agent_play_set_variable",
            "nd_agent_play_sql",
            "nd_agent_play_start_metasync",
            "nd_agent_play_users_of_texts",
            "nd_agent_play_virtual_node",
            "rrdcontext_post_process_queued_contexts",
            "stream_control_backfill_query_finished",
            "stream_control_backfill_query_started",
            "test_clock_let_go",
            "test_clock_set",
            "test_clock_set_step",
        ],
    ),
    // tests/health-engine: the loop of the health thread in each scenario, the metadata thread in test_log.py, the steps
    // `busy` and `stop`
    (
        "services.rs",
        &[
            "commit_alert_transitions",
            "metadata_is_running",
            "nd_agent_ends",
            "nd_agent_service_goes_on",
            "stream_control_health_should_be_running",
            "worker_is_busy",
            "worker_is_idle",
            "worker_register",
            "worker_register_job_name",
            "worker_unregister",
        ],
    ),
    // -W alertqueuetest and healthconfigtest; tests/health-engine, the database of alerts.d
    (
        "sql.rs",
        &[
            "finalize_self_prepared_sql_statements",
            "nd_agent_sql_free",
            "nd_agent_sql_of_agent",
            "nd_agent_sql_reader_of_agent",
            "nd_agent_sql_run",
            "sqlite3_close_v2",
        ],
    ),
    // tests/health-engine, test_alert_rules.py
    ("statistics.rs", &["nd_agent_count_sql"]),
    // tests/health-engine, the values in messages and the answer of /api/v3/alerts
    (
        "text.rs",
        &["format_value_and_unit", "rrdlabels_sanitize_name"],
    ),
];

/// What a crate depends on when it is built, for any target: names, with the paths that the manifest has for them.
fn dependencies(manifest: &str) -> Vec<(&str, Option<&str>)> {
    let path = |line: &'_ str| -> Option<(usize, usize)> {
        let start = line.find("path = \"")? + "path = \"".len();
        Some((start, start + line[start..].find('"')?))
    };

    let mut found = Vec::new();
    // `[dependencies]` has one in each line, `[dependencies.name]` is about one
    let (mut is_list, mut is_one) = (false, false);
    for line in manifest.lines() {
        let path = path(line).map(|(start, end)| &line[start..end]);
        if let Some(header) = line.strip_prefix('[') {
            let header = header.trim_end_matches(']');
            is_list = header == "dependencies" || header.ends_with(".dependencies");
            let one = header.rsplit_once("dependencies.");
            let one = one.filter(|(before, _)| before.is_empty() || before.ends_with('.'));
            is_one = one.is_some();
            found.extend(one.map(|(_, name)| (name, None)));
        } else if is_one {
            if let (Some(path), Some(last)) = (path, found.last_mut()) {
                last.1 = Some(path);
            }
        } else if is_list && line.starts_with(|first: char| first.is_ascii_alphanumeric()) {
            let name = line.split([' ', '.', '=']).next().expect("a first part");
            found.push((name, path));
        }
    }
    found
}

/// The directories of the crates that are linked into the Agent.
fn linked(crates: &Path) -> BTreeSet<PathBuf> {
    let read = |path: &Path| fs::read_to_string(path).expect("a manifest");
    let workspace = read(&crates.join("Cargo.toml"));
    let shared: BTreeMap<_, _> = dependencies(&workspace).into_iter().collect();

    let mut found = BTreeSet::new();
    let mut left = vec![crates.join("netdata-rust")];
    while let Some(next) = left.pop() {
        let next = next.canonicalize().expect("the directory of a crate");
        let manifest = read(&next.join("Cargo.toml"));
        for (name, path) in dependencies(&manifest) {
            let shared = shared.get(name).copied().flatten();
            left.extend(path.map(|path| next.join(path)));
            left.extend(shared.map(|path| crates.join(path)));
        }
        found.insert(next);
    }
    found
}

/// The lines that begin the declarations of functions and variables of C.
fn declarations(text: &str) -> impl Iterator<Item = &str> {
    let blocks = text.match_indices("extern \"").filter_map(|(at, start)| {
        let (_, after) = text[at + start.len()..].split_once('"')?;
        after.strip_prefix(" {")
    });
    blocks.flat_map(|block| {
        let end = block
            .find("\n}")
            .unwrap_or(block.len())
            .min(block.find("\n    }").unwrap_or(block.len()));
        block[..end].lines().map(str::trim_start).filter(|line| {
            let line = line.strip_prefix("pub").map_or(*line, |rest| {
                let scope = rest.strip_prefix('(').and_then(|rest| rest.split_once(')'));
                scope.map_or(rest, |(_, rest)| rest).trim_start()
            });
            let line = line.strip_prefix("unsafe ").unwrap_or(line);
            let line = line.strip_prefix("safe ").unwrap_or(line);
            line.starts_with("fn ") || line.starts_with("static ")
        })
    })
}

/// The names of the functions that begin with one of these lines.
fn names<'a>(lines: impl Iterator<Item = &'a str>) -> BTreeSet<&'a str> {
    let after = |line: &'a str| line.split_once("fn ").map(|(_, rest)| rest);
    lines
        .filter_map(after)
        .filter_map(|rest| rest.split('(').next())
        .collect()
}

fn search(crates: &Path, directory: &Path, found: &mut Vec<(String, usize)>) {
    for entry in fs::read_dir(directory).expect("the source of a crate") {
        let path = entry.expect("a file").path();
        if path.is_dir() {
            search(crates, &path, found);
        } else if path.extension().is_some_and(|extension| extension == "rs") {
            let count = declarations(&fs::read_to_string(&path).expect("a file")).count();
            if count > 0 {
                let name = path.strip_prefix(crates).expect("a file of a crate");
                found.push((name.to_str().expect("a plain name").to_owned(), count));
            }
        }
    }
}

#[test]
fn only_this_crate_declares_functions_of_c() {
    let own = Path::new(env!("CARGO_MANIFEST_DIR"));
    let crates = own.parent().expect("the workspace");
    let crates = &crates.canonicalize().expect("the workspace");
    let linked = linked(crates);
    assert!(
        ["netdata-agent", "netdata-health", "health-engine"]
            .iter()
            .all(|name| linked.contains(&crates.join(name))),
        "{linked:?}"
    );

    let mut found = Vec::new();
    for directory in linked
        .iter()
        .filter(|name| !name.ends_with("netdata-agent"))
    {
        search(crates, &directory.join("src"), &mut found);
    }
    assert!(
        found.is_empty(),
        "declare functions of C in src/sys of netdata-agent, see its AGENTS.md: {found:?}"
    );
}

#[test]
fn only_one_crate_calls_sqlite() {
    let own = Path::new(env!("CARGO_MANIFEST_DIR"));
    let crates = own.parent().expect("the workspace");
    let of_sqlite = |name: &str| ["rusqlite", "libsqlite3-sys"].contains(&name);
    let calls = |directory: &PathBuf| {
        let manifest = fs::read_to_string(directory.join("Cargo.toml")).expect("a manifest");
        let mut names = dependencies(&manifest).into_iter().map(|(name, _)| name);
        names.any(of_sqlite)
    };
    let linked = linked(&crates.canonicalize().expect("the workspace"));
    let found = linked.iter().filter(|directory| calls(directory));
    let found: Vec<_> = found
        .filter_map(|directory| directory.file_name())
        .collect();
    assert_eq!(
        found,
        ["netdata-database"],
        "SQL belongs to netdata-database, see its AGENTS.md"
    );
}

#[test]
fn a_declaration_is_found_in_any_form() {
    let text = r#"
unsafe extern "C" {
    // a comment about fn a();
    fn a(call: extern "C" fn());
    pub fn b();
    pub(crate) fn c();
    pub(in crate::x) unsafe fn d();
    pub safe fn e();
    safe fn f();
}
pub extern "C" fn no() {
    fn no() {}
}
mod inner {
    extern "C-unwind" {
        fn g();
        pub static h: i32;
    }
    fn no() {}
}
"#;
    assert_eq!(declarations(text).count(), 8);
    let names = names(declarations(text)).into_iter();
    assert_eq!(names.collect::<String>(), "abcdefg");
}

#[test]
fn a_dependency_is_found_in_any_form() {
    let manifest = r#"
[package]
name = "no"

[dependencies]
# a comment
a.workspace = true
b = { version = "1", path = "../b" }

[target.'cfg(unix)'.dependencies]
c = "1"

[dependencies.d]
path = "../d"
features = ["no"]

[target.'cfg(unix)'.dependencies.e]
version = "1"

[dev-dependencies]
no = "1"

[build-dependencies.no]
path = "../no"
"#;
    let expected = [
        ("a", None),
        ("b", Some("../b")),
        ("c", None),
        ("d", Some("../d")),
        ("e", None),
    ];
    assert_eq!(dependencies(manifest), expected);
}

#[test]
fn each_function_has_a_proof() {
    let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    for entry in fs::read_dir(source.join("sys")).expect("the declarations") {
        let path = entry.expect("a file").path();
        let file = path.file_name().expect("a name").to_str().expect("a name");
        let declared = fs::read_to_string(&path).expect("a file");
        let declared = names(declarations(&declared));
        // One that is not there has no fake.
        let fake = fs::read_to_string(source.join("fake").join(file)).unwrap_or_default();
        let faked = fake.split("agent_functions! {").skip(1);
        let faked = names(faked.flat_map(str::lines).map(str::trim_start));

        let tested = TESTED_IN_AGENT.iter().find(|(tested, _)| *tested == file);
        let tested: BTreeSet<_> = tested.map_or(&[][..], |(_, names)| names).iter().collect();
        let without_fake = declared.iter().filter(|name| !faked.contains(**name));
        let without_fake: BTreeSet<_> = without_fake.collect();
        assert_eq!(
            without_fake, tested,
            "{file}: a function needs a fake and a case, or a test in the Agent, see AGENTS.md"
        );
    }
}
