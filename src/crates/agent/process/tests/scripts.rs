// SPDX-License-Identifier: GPL-3.0-or-later
//! Scripts of alerts as real processes: lines and signals of the shell of Unix. `nd-health` runs those of Windows in its
//! `tests/windows.rs`.
#![cfg(unix)]

use nd_process::scripts::{Processes, Script, Scripts as _};
use nd_process::{Spawner, StderrLimits, TracingLog};
use std::{
    fs,
    sync::Arc,
    time::{Duration, Instant},
};

fn processes(runtime: &tokio::runtime::Runtime) -> Processes {
    let log = Arc::new(TracingLog::new(|_| {}));
    let limits = StderrLimits {
        line_max: 1024,
        lines: 100,
        period: Duration::from_secs(1),
    };
    let spawner = Spawner::new(log, limits).unwrap();
    let environment = vec![("NETDATA_TEST_WORD".into(), "of the daemon".into())];
    Processes::new(spawner, runtime.handle().clone(), environment)
}

fn wait(script: &mut dyn Script) -> i32 {
    let start = Instant::now();
    loop {
        if let Some(code) = script.result() {
            return code;
        }
        assert!(start.elapsed() < Duration::from_secs(20), "no end");
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn a_script_gets_its_arguments_and_gives_its_code() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let processes = processes(&runtime);
    let directory = tempfile::tempdir().unwrap();
    let out = directory.path().join("out");
    let line = format!(
        "exec /bin/sh -c 'printf \"%s|\" \"$@\" \"$NETDATA_TEST_WORD\" >{}; exit 3' x 'a b' '$c'",
        out.display()
    );
    let mut script = processes.start(line.as_bytes()).expect("a script");
    assert_eq!(wait(&mut *script), 3);
    assert_eq!(fs::read_to_string(out).unwrap(), "a b|$c|of the daemon|");
}

#[test]
fn a_script_ends_with_a_code() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let processes = processes(&runtime);
    for (line, code) in [
        ("exit 3", 3),
        ("kill -TERM $$", 0),
        ("kill -PIPE $$", 0),
        ("kill -KILL $$", -1),
        // what stays in the background is not waited for
        ("sleep 30 & exit 0", 0),
    ] {
        let mut script = processes.start(line.as_bytes()).expect("a script");
        assert_eq!(wait(&mut *script), code, "{line}");
    }
}

#[test]
fn a_script_that_is_dropped_is_stopped() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let processes = processes(&runtime);
    let directory = tempfile::tempdir().unwrap();
    let out = directory.path().join("out");
    let line = format!("sleep 1; echo late >{}", out.display());
    drop(processes.start(line.as_bytes()).expect("a script"));
    std::thread::sleep(Duration::from_millis(1500));
    assert!(!out.exists());
}
