// SPDX-License-Identifier: GPL-3.0-or-later
//! Scripts of alerts as real processes: lines and signals of the shell of Unix. The tests of `nd-health` run those of Windows.

use nd_process::scripts::{Processes, Script, Scripts as _};
use nd_process::{Spawner, StderrLimits, TracingLog};
use nd_test::{wait_for, wait_until};
use std::{fs, sync::Arc, time::Duration};

use crate::support::exists;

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
    wait_for("the end of a script", || script.result())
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
        ("sleep 180 & exit 0", 0),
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
    let file = directory.path().join("pid");
    let line = format!("echo $$ >{}; exec sleep 180", file.display());
    let script = processes.start(line.as_bytes()).expect("a script");
    let pid = wait_for("the script", || {
        fs::read_to_string(&file).ok()?.trim().parse().ok()
    });
    drop(script);
    wait_until("the end of the script", || !exists(pid));
}
