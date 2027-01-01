// SPDX-License-Identifier: GPL-3.0-or-later
//! The notification scripts of users on Windows: `.ps1`, `.bat` and `.exe` get the arguments and the environment as they
//! are, their exit code is kept, and a script that hangs is ended with what it started.
//!
//! It has a `main` of its own, since a copy of it is the `.exe` of a user.

#[cfg(windows)]
mod windows {
    use std::path::Path;
    use std::process::Command as Program;
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    use nd_health::{Processes, Script, Scripts as _};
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

    /// What the copy `notify.exe` does.
    fn notify() -> ! {
        let mut all: Vec<String> = std::env::args().skip(1).collect();
        all.push(std::env::var(WORD).unwrap_or_default());
        let out = std::env::var_os(OUT).expect("where to write");
        std::fs::write(out, all.join("\0")).expect("the output");
        std::process::exit(3)
    }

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

    fn code(mut script: Box<dyn Script>) -> i32 {
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(60) {
            if let Some(code) = script.result() {
                return code;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        panic!("the script did not end");
    }

    fn runs(id: &str) -> bool {
        let filter = format!("PID eq {id}");
        let list = Program::new("tasklist")
            .args(["/nh", "/fi", &filter])
            .output();
        let list = list.expect("tasklist").stdout;
        String::from_utf8_lossy(&list).contains(id)
    }

    pub fn run() {
        let this = std::env::current_exe().expect("this program");
        if this.file_name().is_some_and(|name| name == "notify.exe") {
            notify();
        }
        let directory = tempfile::tempdir().expect("a directory");
        let scripts = directory.path().join("my scripts é");
        std::fs::create_dir(&scripts).expect("a directory");
        std::fs::copy(&this, scripts.join("notify.exe")).expect("a copy");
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

        let mut failed = 0;
        for name in ["notify.exe", "notify.ps1", "notify.bat"] {
            _ = std::fs::remove_file(&out);
            let script = processes.start(&line(&scripts.join(name)));
            let code = code(script.expect("the script starts"));
            let got = std::fs::read(&out).unwrap_or_default();
            let got = String::from_utf8_lossy(&got);
            let got: Vec<&str> = got.split('\0').collect();
            let expected = expected();
            let wrong: Vec<_> = (0..expected.len().max(got.len()))
                .filter(|at| got.get(*at).copied() != expected.get(*at).map(String::as_str))
                .map(|at| (at, expected.get(at), got.get(at)))
                .collect();
            println!(
                "{name}: exit code {code}, {} values, {} differ",
                got.len(),
                wrong.len()
            );
            for one in &wrong {
                println!("  {one:?}");
            }
            failed += usize::from(code != 3 || !wrong.is_empty());
        }

        _ = std::fs::remove_file(&out);
        let script = processes
            .start(&line(&scripts.join("hangs.ps1")))
            .expect("the script starts");
        let start = Instant::now();
        let child = loop {
            let id = std::fs::read_to_string(&out).unwrap_or_default();
            if !id.is_empty() {
                break id;
            }
            assert!(
                start.elapsed() < Duration::from_secs(60),
                "the script started nothing"
            );
            std::thread::sleep(Duration::from_millis(100));
        };
        let was_running = runs(&child);
        drop(script);
        std::thread::sleep(Duration::from_secs(3));
        let is_running = runs(&child);
        println!(
            "hangs.ps1: its child ran: {was_running}, after the script was stopped: {is_running}"
        );
        failed += usize::from(!was_running || is_running);

        // nothing would change with another try. This program is in no installation, so there is no shell either
        for name in ["missing.ps1", "notify.sh"] {
            let script = processes.start(&line(&scripts.join(name)));
            let code = script.and_then(|mut script| script.result());
            println!("{name}, which cannot start: {code:?}");
            failed += usize::from(code != Some(127));
        }

        assert_eq!(failed, 0, "cases failed");
        println!("all cases passed");
    }
}

fn main() {
    #[cfg(windows)]
    windows::run();
}
