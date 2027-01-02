// SPDX-License-Identifier: GPL-3.0-or-later
//! What is listed, streamed and refused. The expected values are what netdata v2.13.0-2773-g5e09cda807 answered
//! with the same plugin registrations: `/api/v1/functions`, `/api/v2/functions`, the lines it streamed to a fake
//! parent, and the answers to that parent's calls.

use std::sync::Arc;

use nd_functions::*;
use nd_text::{JsonOptions, JsonWriter};
use serde_json::{Value, json};

use crate::fixture::*;

/// The registrations of the probe plugin, as the daemon's plugin reader passes them on.
fn probe(host: &HostFunctions, remote: &Arc<dyn Provider>) {
    let define =
        |name: &str, timeout_s, help: &str, tags: &str, access: &str, priority, version| {
            host.register(
                Origin::Plugin,
                Definition {
                    name: name.as_bytes(),
                    help: help.as_bytes(),
                    tags: tags.as_bytes(),
                    timeout_s,
                    priority,
                    version,
                    access: Access::from_hex_or_role(access.as_bytes()),
                },
                remote.clone(),
            )
        };
    assert!(define("echo", 10, "echo help", "top", "any", 5, 3));
    assert!(define(
        "fn-member",
        10,
        "needs member",
        "logs",
        "member",
        100,
        0
    ));
    assert!(define("fn-admin", 10, "needs admin", "", "admin", 100, 0));
    assert!(define("fn-comm", 10, "commercial", "top", "0x5", 100, 0));
    assert!(define(
        "fn-hidden",
        10,
        "hidden one",
        "top hidden",
        "any",
        100,
        0
    ));
    assert!(define("__under", 10, "under", "top", "any", 100, 0));
    assert!(!define("config", 10, "reserved", "top", "any", 100, 0));
    assert!(!define(" \tconfig x", 10, "reserved", "top", "any", 100, 0));
    assert!(!define("__", 10, "no name", "top", "any", 100, 0));
    assert!(define(
        "  spaced   name  ",
        10,
        "with 'quotes' here",
        "top",
        "any",
        100,
        0
    ));
}

fn daemon_config(host: &HostFunctions) {
    let dyncfg = Definition {
        help: b"Dynamic configuration",
        tags: b"config",
        ..definition("config", 120)
    };
    assert!(host.register(Origin::Daemon, dyncfg, local(|_| text(""))));
}

fn parsed(write: impl FnOnce(&mut JsonWriter)) -> Value {
    let mut json = JsonWriter::new(JsonOptions::MINIFY);
    write(&mut json);
    serde_json::from_slice(&json.finalize()).unwrap()
}

fn entry(help: &str, version: u32, tags: &str, access: &[&str], priority: i32) -> Value {
    json!({"help": help, "timeout": 10, "version": version, "options": ["GLOBAL"], "tags": tags,
           "access": access, "priority": priority})
}

#[test]
fn the_functions_of_a_host_are_listed_as_in_c() {
    let functions = Functions::default();
    let host = functions.host(());
    let (remote, _wire) = plugin();
    let remote: Arc<dyn Provider> = remote;
    probe(&host, &remote);
    daemon_config(&host);

    let member = &[
        "signed-in",
        "same-space",
        "anonymous-data",
        "sensitive-data",
    ];
    let admin = &[
        "signed-in",
        "same-space",
        "anonymous-data",
        "sensitive-data",
        "view-config",
        "edit-config",
    ];
    let anonymous = &["anonymous-data"];
    assert_eq!(
        parsed(|j| host.write_json(j)),
        json!({"functions": {
            "echo": entry("echo help", 3, "top", anonymous, 5),
            "fn-member": entry("needs member", 0, "logs", member, 100),
            "fn-admin": entry("needs admin", 0, "top", admin, 100),
            "fn-comm": entry("commercial", 0, "top", &["signed-in", "commercial"], 100),
            "spaced name": entry("with 'quotes' here", 0, "top", anonymous, 100),
        }})
    );
    host.close();
    assert_eq!(parsed(|j| host.write_json(j)), json!({}));
}

#[test]
fn a_function_of_several_hosts_is_listed_once_with_its_hosts() {
    let functions = Functions::default();
    let (a, b) = (functions.host(()), functions.host(()));
    let (remote, _wire) = plugin();
    let echo = Definition {
        version: 3,
        priority: 5,
        ..definition("echo", 10)
    };
    a.register(Origin::Plugin, echo, remote.clone());
    b.register(Origin::Child, echo, remote.clone());
    b.register(Origin::Child, definition("other", 10), remote.clone());

    let mut all = FunctionsAcrossHosts::default();
    all.add(0, &a);
    all.add(1, &b);
    assert_eq!(
        parsed(|j| all.write_json(j, false)),
        json!({"functions": [
            {"name": "echo", "help": "help", "ni": [0, 1], "priority": 5, "version": 3, "tags": "top",
             "access": ["anonymous-data"]},
            {"name": "other", "help": "help", "ni": [1], "priority": 100, "version": 0, "tags": "top",
             "access": ["anonymous-data"]},
        ]})
    );
    assert_eq!(
        parsed(|j| all.write_json(j, true))["functions"][0],
        json!({"name": "echo", "help": "help", "tags": "top", "access": ["anonymous-data"]})
    );
}

#[test]
fn functions_and_their_removal_are_streamed_to_a_parent_as_in_c() {
    let functions = Functions::default();
    let hooks = Hooks {
        streaming: true,
        ..Hooks::default()
    };
    let host = functions.host(hooks.clone());
    let (remote, _wire) = plugin();
    let remote: Arc<dyn Provider> = remote;
    probe(&host, &remote);
    daemon_config(&host);
    // every registration but that of dynamic configuration may change what Cloud is told
    assert_eq!(
        *hooks.changes.lock().unwrap(),
        [true, true, true, true, true, true, true, false]
    );

    // the lines that C streamed, which it ordered by registration
    let mut lines = [
        r#"FUNCTION GLOBAL "echo" 10 "echo help" "top" 0x8 5 3"#,
        r#"FUNCTION GLOBAL "fn-member" 10 "needs member" "logs" 0x1b 100 0"#,
        r#"FUNCTION GLOBAL "fn-admin" 10 "needs admin" "top" 0x7b 100 0"#,
        r#"FUNCTION GLOBAL "fn-comm" 10 "commercial" "top" 0x5 100 0"#,
        r#"FUNCTION GLOBAL "fn-hidden" 10 "hidden one" "top hidden" 0x8 100 0"#,
        r#"FUNCTION GLOBAL "__under" 10 "under" "top" 0x8 100 0"#,
        r#"FUNCTION GLOBAL "spaced name" 10 "with 'quotes' here" "top" 0x8 100 0"#,
    ];
    lines.sort_by_key(|l| l.split('"').nth(1).map(str::to_owned));
    let config = r#"FUNCTION GLOBAL config 120 "Dynamic configuration" "config" 0x8 1000"#;
    let update = |dyncfg| String::from_utf8(host.stream_update(true, dyncfg)).unwrap();
    assert_eq!(update(true), format!("{}\n{config}\n", lines.join("\n")));
    assert_eq!(update(false), format!("{}\n", lines.join("\n")));

    // the removal comes before the list, once; dynamic configuration is never removed this way
    assert!(!host.unregister(b"config", Remover::Plugin(&remote)));
    assert!(!host.unregister(b"config", Remover::Child));
    assert!(host.unregister(b"echo", Remover::Plugin(&remote)));
    assert!(update(true).starts_with("FUNCTION_DEL GLOBAL \"echo\"\nFUNCTION GLOBAL"));
    assert!(!update(true).contains("FUNCTION_DEL"));
    assert!(host.unregister(b"fn-hidden", Remover::Child));
    assert!(
        !String::from_utf8(host.stream_update(false, true))
            .unwrap()
            .contains("FUNCTION_DEL")
    );
    assert!(!update(true).contains("FUNCTION_DEL"));
    assert!(host.unregister(b"config", Remover::Daemon));
    assert!(!update(true).contains("config"));
}

#[test]
fn only_its_own_connection_removes_a_plugin_function() {
    let s = setup();
    let other: Arc<dyn Provider> = plugin().0;
    assert!(!s.host.unregister(b"slow", Remover::Plugin(&other)));
    assert!(!s.host.unregister(b"nope", Remover::Daemon));
    let own: Arc<dyn Provider> = s.remote.clone();
    assert!(s.host.unregister(b"slow", Remover::Plugin(&own)));
}

#[test]
fn the_manifest_stays_the_same_when_a_function_comes_again() {
    let functions = Functions::default();
    let host = functions.host(());
    let (remote, _wire) = plugin();
    let negative = Definition {
        priority: -3,
        ..definition("b", 10)
    };
    host.register(Origin::Plugin, negative, remote.clone());
    host.register(Origin::Plugin, definition("a", 10), remote.clone());
    host.register(Origin::Plugin, definition("__c", 10), remote.clone());
    let manifest = host.manifest();
    let names: Vec<_> = manifest
        .iter()
        .map(|f| (f.name.as_str(), f.priority))
        .collect();
    assert_eq!(names, [("a", 100), ("b", 100)]);
    host.register(Origin::Plugin, negative, remote.clone());
    assert_eq!(host.manifest(), manifest);
}

/// What the fake parent was answered for the same commands and permissions.
#[test]
fn a_caller_without_the_rights_is_told_what_is_missing() {
    let functions = Functions::default();
    let host = functions.host(());
    let (remote, _wire) = plugin();
    let remote: Arc<dyn Provider> = remote;
    probe(&host, &remote);
    let denied = |command: &str, access: u32, restricted| {
        let reply = host
            .authorize(command.as_bytes(), Access(access), restricted)
            .unwrap_err();
        let body = error(&reply);
        (reply.status, body)
    };

    assert_eq!(denied("nope", 0x7ff, true).0, 404);
    assert_eq!(denied("", 0x7ff, true).0, 404);
    // anonymous callers are asked to sign in
    assert_eq!(denied("fn-member", 0x8, true).0, 412);
    assert_eq!(denied("fn-hidden", 0x8, false).0, 412);
    assert_eq!(denied("fn-hidden", 0x9, false).0, 403);
    assert_eq!(denied("fn-member", 0x1, true).0, 403);
    let (status, body) = denied("fn-admin", 0x1b, true);
    assert_eq!(status, 403);
    assert_eq!(
        body["errorMessage"],
        "This feature requires additional permissions: view-config, edit-config."
    );
    let (status, body) = denied("fn-comm", 0x3, true);
    assert_eq!(
        (status, &body["errorMsgKey"]),
        (403, &json!("ErrCommercialRequired"))
    );
}

#[test]
fn the_words_behind_the_name_are_arguments() {
    let host = Functions::default().host(());
    let (remote, _wire) = plugin();
    let remote: Arc<dyn Provider> = remote;
    probe(&host, &remote);
    let found = host.authorize(b"spaced\t name  x y", Access::ANY, false);
    assert_eq!(found.unwrap().name, "spaced name");
    let long = format!("echo {}", "x".repeat(40_000));
    assert!(host.authorize(long.as_bytes(), Access::ANY, false).is_ok());

    assert!(is_dyncfg_command(b"  config tree"));
    assert!(!is_dyncfg_command(b"configure"));
}

#[test]
fn a_right_is_known_by_its_name() {
    assert_eq!(access_from_name("edit-config"), Access(0x40));
    assert_eq!(access_from_name("none"), Access(0));
}

#[test]
fn a_quote_in_a_help_text_does_not_change_the_rights_that_a_parent_reads() {
    let host = Functions::default().host(());
    let (remote, _) = plugin();
    let definition = Definition {
        help: b"Show \"top\"\nitems\\",
        tags: b"hidden",
        access: Access::from_hex_or_role(b"0x13"),
        ..definition("secret", 10)
    };
    assert!(host.register(Origin::Plugin, definition, remote));
    let line = String::from_utf8(host.stream_update(false, false)).unwrap();
    assert!(
        line.contains("\"Show 'top' items\" \"hidden\" 0x13 "),
        "{line}"
    );
    assert_eq!(line.lines().count(), 1);
}
