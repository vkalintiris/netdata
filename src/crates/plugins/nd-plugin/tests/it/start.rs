// SPDX-License-Identifier: GPL-3.0-or-later
use crate::daemon::spawn;

#[test]
fn the_version_goes_to_stdout() {
    let ended = spawn(&["--version"]).end();
    assert_eq!((ended.code, ended.lines.len()), (Some(0), 1), "{ended:?}");
    assert!(ended.lines[0].starts_with("test.plugin v"), "{ended:?}");
}

#[test]
fn the_help_goes_to_stderr() {
    for word in ["-h", "--help", "help"] {
        let ended = spawn(&[word]).end();
        assert_eq!((ended.code, ended.lines.len()), (Some(0), 0), "{ended:?}");
        for text in ["COLLECTION_FREQUENCY", "as NAME"] {
            assert!(ended.log.contains(text), "{word}: {ended:?}");
        }
    }
}

#[test]
fn an_argument_that_nobody_knows_is_an_error() {
    let ended = spawn(&["nonsense"]).end();
    assert_eq!(ended.code, Some(1));
    let complaint = "cannot understand 'nonsense'";
    assert!(ended.log.contains(complaint), "{ended:?}");
}

/// The plugin looks itself, and panics if something is there.
#[test]
fn nothing_of_the_caller_stays() {
    let ended = spawn(&["as", "environment"]).end();
    assert_eq!(ended.code, Some(0), "{ended:?}");
}

#[test]
fn it_collects_until_it_is_told_to_quit() {
    let daemon = spawn(&["1", "as", "collector"]);
    let first = daemon.until("END");
    assert!(first[0].starts_with("CHART \"test.ticks\""), "{first:?}");
    assert!(first.contains(&"SET \"ticks\" = 1".to_owned()));
    assert_eq!(daemon.until("END").len(), 3);
    let ended = daemon.quit();
    assert_eq!(ended.code, Some(0));
    assert!(ended.log.contains("noise"), "stdout of libraries is stderr");
    assert!(ended.log.contains("source=collector"), "{ended:?}");
}

#[test]
fn charts_may_say_another_plugin() {
    let daemon = spawn(&["1", "as", "renamed"]);
    let first = daemon.until("END");
    assert!(first[0].contains("\"test\" \"ticks\""), "{first:?}");
    assert_eq!(daemon.quit().code, Some(0));
}
