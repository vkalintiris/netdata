// SPDX-License-Identifier: GPL-3.0-or-later
//! The notification scripts of users on Windows: `.ps1`, `.bat` and `.exe` get the arguments and the environment as they
//! are, their exit code is kept, and a script that hangs is ended with what it started.

#![cfg(windows)]

use std::path::{Path, PathBuf};
use std::process::Command as Program;
use std::sync::Arc;

use nd_process::scripts::{Processes, Script, Scripts as _};
use nd_process::{Spawner, StderrLimits, TracingLog};
use netdata_health_engine::message::Command;

/// Where a script writes what it got.
const OUT: &str = "NOTIFY_OUT";
const WORD: &str = "NETDATA_TEST_WORD";
const SAID: &str = "a word of the daemon: \"é\" 100%";

const AWKWARD: &str = r#"say "hi" it's 50% %PATH% !x! & | < > ^ ( ) ; , = C:\x\"#;
const LETTERS: &str = "héllo ✓ λ 漢";
const TWO_LINES: &str = "first\r\nsecond";

const PS1: &str = "$all = @($args) + $env:NETDATA_TEST_WORD\r\n\
    [IO.File]::WriteAllText($env:NOTIFY_OUT, ($all -join [char]0))\r\n\
    exit 3\r\n";
const BAT: &str = "@\"%~dp0notify.exe\" %*\r\n@exit /b %ERRORLEVEL%\r\n";
const HANGS: &str = "$child = Start-Process ping.exe -ArgumentList '-n 120 127.0.0.1' -PassThru -NoNewWindow\r\n\
    [IO.File]::WriteAllText($env:NOTIFY_OUT, \"$($child.Id)\")\r\n\
    Start-Sleep 120\r\n";

fn line(script: &Path) -> Vec<u8> {
    let script = script.to_str().expect("a path of Unicode");
    let command = Command {
        script: script.as_bytes(),
        recipient: AWKWARD.as_bytes(),
        registry_hostname: b"host",
        entry: 1,
        alert: 2,
        event: 3,
        when: 4,
        name: LETTERS.as_bytes(),
        chart: b"system.cpu",
        status: b"WARNING",
        old_status: b"CLEAR",
        value: -1.0,
        old_value: f64::NAN,
        source: br"line=1,file=C:\Program Files\Netdata\etc\netdata\health.d/x.conf",
        duration: 5,
        raised_for: 6,
        units: b"",
        info: TWO_LINES.as_bytes(),
        value_text: b"-1 %",
        old_value_text: b"-nan",
        expression: b"$this > 1",
        details: AWKWARD.as_bytes(),
        warning_count: 0,
        critical_count: 0,
        warnings: b"",
        criticals: b"",
        class: b"Unknown",
        edit: b"",
        machine_guid: b"guid",
        transition: b"transition",
        summary: AWKWARD.as_bytes(),
        context: b"system.cpu",
        component: b"",
        kind: b"",
    };
    command.line().expect("a line")
}

/// The arguments as the script has to get them, then the variable.
fn expected() -> Vec<String> {
    let all = [
        AWKWARD,
        "host",
        "1",
        "2",
        "3",
        "4",
        LETTERS,
        "system.cpu",
        "WARNING",
        "CLEAR",
        "-1",
        "nan",
        r"line=1,file=C:\Program Files\Netdata\etc\netdata\health.d/x.conf",
        "5",
        "6",
        "",
        "first__second",
        "-1 %",
        "nan",
        "_this > 1",
        AWKWARD,
        "0",
        "0",
        "",
        "",
        "Unknown",
        "",
        "guid",
        "transition",
        AWKWARD,
        "system.cpu",
        "",
        "",
        SAID,
    ];
    all.map(str::to_owned).to_vec()
}

/// `notify.exe` of the scripts: the example `health-notify`, which a plain `cargo test` builds. A copy of the test program
/// looks for it beside itself.
fn helper() -> PathBuf {
    let test = std::env::current_exe().expect("the program of the tests");
    // cargo puts the examples into a directory of some level above the tests
    test.ancestors()
        .skip(1)
        .flat_map(|directory| [directory.to_owned(), directory.join("examples")])
        .map(|directory| directory.join("health-notify.exe"))
        .find(|helper| helper.is_file())
        .expect("health-notify.exe, beside the tests or among the examples")
}

/// A directory of scripts, with a space and a letter outside ASCII in its name, and what runs them.
struct Fixture {
    scripts: PathBuf,
    out: PathBuf,
    processes: Processes,
    _runtime: tokio::runtime::Runtime,
    _directory: tempfile::TempDir,
}

fn fixture() -> Fixture {
    let directory = tempfile::tempdir().expect("a directory");
    let scripts = directory.path().join("my scripts é");
    std::fs::create_dir(&scripts).expect("a directory");
    std::fs::copy(helper(), scripts.join("notify.exe")).expect("a copy");
    std::fs::write(scripts.join("notify.ps1"), PS1).expect("a file");
    std::fs::write(scripts.join("notify.bat"), BAT).expect("a file");
    std::fs::write(scripts.join("hangs.ps1"), HANGS).expect("a file");
    std::fs::write(scripts.join("notify.sh"), "#!/bin/sh\n").expect("a file");
    let out = directory.path().join("out");

    let runtime = tokio::runtime::Runtime::new().expect("a runtime");
    let spawner = Spawner::new(Arc::new(TracingLog::new(|_| {})), StderrLimits::default())
        .expect("a spawner");
    let environment = vec![
        (OUT.to_owned(), out.clone().into_os_string()),
        (WORD.to_owned(), SAID.into()),
    ];
    let processes = Processes::new(spawner, runtime.handle().clone(), environment);
    Fixture {
        scripts,
        out,
        processes,
        _runtime: runtime,
        _directory: directory,
    }
}

fn code(mut script: Box<dyn Script>) -> i32 {
    nd_test::wait_for("the end of a script", || script.result())
}

fn runs(id: &str) -> bool {
    let filter = format!("PID eq {id}");
    let list = Program::new("tasklist")
        .args(["/nh", "/fi", &filter])
        .output();
    let list = list.expect("tasklist").stdout;
    String::from_utf8_lossy(&list).contains(id)
}

#[test]
fn each_kind_of_script_gets_the_arguments_and_its_exit_code_is_kept() {
    let fixture = fixture();
    for name in ["notify.exe", "notify.ps1", "notify.bat"] {
        _ = std::fs::remove_file(&fixture.out);
        let script = fixture.processes.start(&line(&fixture.scripts.join(name)));
        let code = code(script.expect("the script starts"));
        let got = std::fs::read(&fixture.out).unwrap_or_default();
        let got = String::from_utf8_lossy(&got);
        let got: Vec<&str> = got.split('\0').collect();
        assert_eq!(
            (code, got),
            (3, expected().iter().map(|s| &**s).collect()),
            "{name}"
        );
    }
}

#[test]
fn a_script_that_is_dropped_ends_with_what_it_started() {
    let fixture = fixture();
    let script = fixture
        .processes
        .start(&line(&fixture.scripts.join("hangs.ps1")))
        .expect("the script starts");
    let child = nd_test::wait_for("the script to start something", || {
        let id = std::fs::read_to_string(&fixture.out).unwrap_or_default();
        (!id.is_empty()).then_some(id)
    });
    assert!(runs(&child), "the child of the script did not run");
    drop(script);
    nd_test::wait_until("the end of the child of the script", || !runs(&child));
}

/// Nothing would change with another try.
#[test]
fn a_script_that_cannot_start_ends_with_127() {
    let fixture = fixture();
    for name in ["missing.ps1", "notify.sh"] {
        let script = fixture.processes.start(&line(&fixture.scripts.join(name)));
        let code = script.and_then(|mut script| script.result());
        assert_eq!(code, Some(127), "{name}");
    }
}
