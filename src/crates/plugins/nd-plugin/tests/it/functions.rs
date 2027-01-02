// SPDX-License-Identifier: GPL-3.0-or-later
use crate::daemon::{Daemon, spawn};

/// A plugin whose four Functions the daemon knows.
fn started(arguments: &[&str]) -> (Daemon, Vec<String>) {
    let daemon = spawn(arguments);
    // in any order
    let declared = (0..4)
        .filter_map(|_| daemon.until("FUNCTION GLOBAL").pop())
        .collect();
    (daemon, declared)
}

#[test]
fn a_function_is_declared_and_answers() {
    let (mut daemon, declared) = started(&["1", "as", "functions"]);
    let count = "FUNCTION GLOBAL \"count\" 60 \"What's in 'ticks'\" \"top\" 0x13 100 0";
    assert!(
        declared.iter().any(|line| line.starts_with(count)),
        "{declared:?}"
    );

    daemon.say("FUNCTION aaa 10 \"count a b\" 0x13 \"me\"\n");
    let result = daemon.until("FUNCTION_RESULT_END").join("\n");
    assert!(
        result.contains("FUNCTION_RESULT_BEGIN aaa 200 application/json"),
        "{result}"
    );
    assert!(result.contains("{\"a+b\":"), "{result}");
    assert_eq!(daemon.quit().code, Some(0));
}

#[test]
fn a_slow_function_tells_its_progress_until_it_is_cancelled_or_its_time_is_over() {
    let (mut daemon, _) = started(&["1", "as", "functions"]);
    daemon.say("FUNCTION bbb 100 \"slow\" 0x13 \"me\"\n");
    let progress = daemon.until("FUNCTION_PROGRESS");
    assert!(progress.last().unwrap().ends_with("1 10"), "{progress:?}");
    // others are answered meanwhile
    daemon.say("FUNCTION ccc 10 \"count\" 0x13 \"me\"\n");
    daemon.until("FUNCTION_RESULT_BEGIN ccc 200");
    daemon.say("FUNCTION_CANCEL bbb\n");
    daemon.until("FUNCTION_RESULT_BEGIN bbb 499");
    daemon.say("FUNCTION ddd 1 \"slow\" 0x13 \"me\"\n");
    daemon.until("FUNCTION_RESULT_BEGIN ddd 504");
    assert_eq!(daemon.quit().code, Some(0));
}

#[test]
fn a_function_that_panics_or_does_not_exist_is_an_error_for_its_caller() {
    let (mut daemon, _) = started(&["1", "as", "functions"]);
    daemon.say("FUNCTION eee 10 \"broken\" 0x13 \"me\"\n");
    daemon.until("FUNCTION_RESULT_BEGIN eee 500");
    daemon.say("FUNCTION fff 10 \"unknown\" 0x13 \"me\"\n");
    daemon.until("FUNCTION_RESULT_BEGIN fff 404");
    assert_eq!(daemon.quit().code, Some(0));
}

#[test]
fn a_function_under_way_does_not_hold_up_the_end() {
    let (mut daemon, _) = started(&["1", "as", "functions"]);
    daemon.say("FUNCTION ggg 100 \"slow\" 0x13 \"me\"\nQUIT\n");
    let ended = daemon.end();
    assert_eq!(ended.code, Some(0), "{ended:?}");
    assert!(
        ended.lines.iter().any(|line| line.contains("ggg 499")),
        "{ended:?}"
    );
}

#[test]
fn functions_that_hang_hold_up_neither_others_nor_the_end() {
    let (mut daemon, _) = started(&["as", "idle"]);
    // both workers
    daemon.say("FUNCTION aaa 1 \"stuck\" 0x13 \"me\"\nFUNCTION bbb 1 \"stuck\" 0x13 \"me\"\n");
    daemon.until(" 504 ");
    daemon.until(" 504 ");
    daemon.say("FUNCTION ccc 15 \"count\" 0x13 \"me\"\n");
    daemon.until("FUNCTION_RESULT_BEGIN ccc 200");
    daemon.say("FUNCTION ddd 1 \"stuck\" 0x13 \"me\"\n");
    daemon.until("FUNCTION_RESULT_BEGIN ddd 504");
    let ended = daemon.quit();
    assert_eq!(ended.code, Some(0));
    let report = "the Function stuck is stuck";
    assert!(ended.log.contains(report), "{ended:?}");
}

#[test]
fn a_plugin_with_functions_only_ends_with_its_stdin() {
    let (mut daemon, _) = started(&["as", "idle"]);
    daemon.say("FUNCTION aaa 10 \"count\" 0x13 \"me\"\n");
    daemon.until("FUNCTION_RESULT_BEGIN aaa 200");
    daemon.close_stdin();
    assert_eq!(daemon.end().code, Some(0));
}
