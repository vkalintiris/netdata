// SPDX-License-Identifier: GPL-3.0-or-later
//! Rust in the Agent calls C in one place: `src/sys` of this crate. This test finds the declarations elsewhere.
use std::{collections::BTreeSet, fs, path::Path};

/// The files of other crates that still declare functions of C, and how many. They move here: the list MUST NOT grow.
const LEFT: &[(&str, usize)] = &[
    // of the tests, for the player of the scenarios
    ("netdata-health/src/interface.rs", 10),
];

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
            "nd_agent_sql_open",
            "nd_agent_sql_run",
            "sqlite3_close_v2",
        ],
    ),
    // tests/health-engine, the values in messages and the answer of /api/v3/alerts
    (
        "text.rs",
        &["format_value_and_unit", "rrdlabels_sanitize_name"],
    ),
];

/// The lines of one table of a `Cargo.toml`.
fn table<'a>(manifest: &'a str, name: &str) -> impl Iterator<Item = &'a str> {
    let header = format!("[{name}]");
    manifest
        .lines()
        .skip_while(move |line| *line != header)
        .skip(1)
        .take_while(|line| !line.starts_with('['))
}

/// The directories of the crates that are linked into the Agent.
fn linked(crates: &Path) -> BTreeSet<String> {
    let read = |path: &Path| fs::read_to_string(path).expect("a manifest");
    let workspace = read(&crates.join("Cargo.toml"));
    let directory = |name: &str| {
        let start = format!("{name} = {{ path = \"");
        let line =
            table(&workspace, "workspace.dependencies").find_map(|line| line.strip_prefix(&*start));
        line.and_then(|rest| rest.split('"').next())
            .map(str::to_owned)
    };

    let mut found = BTreeSet::new();
    let mut left = vec!["netdata-rust".to_owned()];
    while let Some(next) = left.pop() {
        let manifest = read(&crates.join(&next).join("Cargo.toml"));
        let names =
            table(&manifest, "dependencies").filter_map(|line| line.split([' ', '.']).next());
        left.extend(names.filter_map(directory));
        found.insert(next);
    }
    found
}

/// The lines that begin the declarations of functions and variables of C.
fn declarations(text: &str) -> impl Iterator<Item = &str> {
    let blocks = text.split("extern \"C\" {").skip(1);
    blocks.flat_map(|block| {
        let end = block
            .find("\n}")
            .unwrap_or(block.len())
            .min(block.find("\n    }").unwrap_or(block.len()));
        block[..end].lines().map(str::trim_start).filter(|line| {
            line.starts_with("fn ")
                || line.starts_with("pub fn ")
                || line.starts_with("safe fn ")
                || line.starts_with("static ")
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
    let linked = linked(crates);
    assert!(
        linked.contains("netdata-agent") && linked.contains("netdata-health"),
        "{linked:?}"
    );

    let mut found = Vec::new();
    for name in linked.iter().filter(|name| *name != "netdata-agent") {
        search(crates, &crates.join(name).join("src"), &mut found);
    }
    found.sort();
    let left: Vec<_> = LEFT
        .iter()
        .map(|(file, count)| ((*file).to_owned(), *count))
        .collect();
    assert_eq!(
        found, left,
        "declare functions of C in src/sys of netdata-agent, see its AGENTS.md"
    );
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
