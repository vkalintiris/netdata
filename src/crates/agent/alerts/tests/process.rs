// SPDX-License-Identifier: GPL-3.0-or-later
//! The notification script as a real process of nd-process, with a script of the test.
// lines and signals of the shell of Unix; `nd-health` runs the scripts of Windows in its `tests/windows.rs`
#![cfg(unix)]

use nd_alerts::{Processes, Script, Scripts};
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
    let mut script = processes.start(line.into_bytes()).expect("a script");
    assert_eq!(wait(&mut *script), 3);
    assert_eq!(fs::read_to_string(out).unwrap(), "a b|$c|of the daemon|");
}

#[test]
fn a_script_that_a_signal_ends_has_the_code_that_it_has_for_health_d() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let processes = processes(&runtime);
    for (signal, code) in [("TERM", 0), ("PIPE", 0), ("KILL", -1)] {
        let line = format!("kill -{signal} $$");
        let mut script = processes.start(line.into_bytes()).expect("a script");
        assert_eq!(wait(&mut *script), code, "{signal}");
    }
}

#[test]
fn a_script_that_is_dropped_is_stopped() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let processes = processes(&runtime);
    let directory = tempfile::tempdir().unwrap();
    let out = directory.path().join("out");
    let line = format!("sleep 1; echo late >{}", out.display());
    drop(processes.start(line.into_bytes()).expect("a script"));
    std::thread::sleep(Duration::from_millis(1500));
    assert!(!out.exists());
}
