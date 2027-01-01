// SPDX-License-Identifier: GPL-3.0-or-later
//! Real processes on Windows. The children are this test program again, which plays the part that a variable names. A child
//! that stays holds the lock of a file, so that everybody can see whether it lives.

#![cfg(windows)]

use std::ffi::OsString;
use std::fs::{File, TryLockError};
use std::io::{BufRead as _, Read as _, Write as _};
use std::os::windows::io::AsHandle as _;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use nd_process::plugins::{
    End, Handler, Lines, Plugin, PluginConfig, Report, Settings, Supervisor,
};
use nd_process::{
    Command, Exit, Grace, Limits, Output, RunError, Sent, Spawner, Stderr, StderrLimits,
    StderrLine, StderrLog, Stdin, Stdout,
};
use tokio::io::AsyncReadExt as _;

const PART: &str = "ND_PROCESS_TEST_PART";
const FILE: &str = "ND_PROCESS_TEST_FILE";

/// Before what a part prints, as the test program prints lines of its own.
const MARK: &str = "SAYS ";

fn say(text: &str) {
    let mut out = std::io::stdout().lock();
    let written = write!(out, "\n{MARK}{text}\n").and_then(|()| out.flush());
    // the reader is gone, as for a plugin whose daemon died
    if written.is_err() {
        std::process::exit(9);
    }
}

fn said(output: &[u8]) -> Vec<String> {
    let text = String::from_utf8_lossy(output);
    let lines = text.lines().filter_map(|line| line.strip_prefix(MARK));
    lines.map(str::to_owned).collect()
}

/// Keeps the lock until the end of the process.
fn live(name: &str) {
    let directory = PathBuf::from(std::env::var_os(FILE).unwrap());
    let file = File::create(directory.join(name)).unwrap();
    file.lock().unwrap();
    std::mem::forget(file);
}

fn lives(file: &Path) -> bool {
    File::open(file).is_ok_and(|file| matches!(file.try_lock(), Err(TryLockError::WouldBlock)))
}

async fn wait_until(what: &str, mut ready: impl FnMut() -> bool) {
    let start = Instant::now();
    while !ready() {
        let waited = start.elapsed();
        assert!(waited < Duration::from_secs(60), "waiting for {what}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

fn sleep() -> ! {
    loop {
        std::thread::sleep(Duration::from_secs(1));
    }
}

/// The arguments with which this program plays its part.
const AS_PART: [&str; 3] = ["--exact", "part", "--nocapture"];

/// It is not waited for: what becomes of it is the question.
#[allow(clippy::zombie_processes)]
fn start_grandchild() {
    std::process::Command::new(std::env::current_exe().unwrap())
        .args(AS_PART)
        .env(PART, "grandchild")
        .spawn()
        .unwrap();
}

/// Does nothing unless another test starts it as a child.
#[test]
fn part() {
    let Ok(part) = std::env::var(PART) else {
        return;
    };
    match part.as_str() {
        "arguments" => {
            let args = std::env::args().skip_while(|arg| arg != "--").skip(1);
            args.for_each(|arg| say(&format!("{arg:?}")));
        }
        "environment" => {
            for (name, value) in std::env::vars() {
                say(&format!("{name}={value}"));
            }
        }
        "code" => {
            let code = std::env::args().next_back().unwrap();
            std::process::exit(code.parse().unwrap());
        }
        "crash" => std::process::abort(),
        "echo" => {
            for line in std::io::stdin().lock().lines() {
                say(&line.unwrap());
            }
            eprintln!("the end of stdin");
        }
        "writes nothing" => {
            let stdout = std::io::stdout().as_handle().try_clone_to_owned();
            let mut pipe = File::from(stdout.unwrap());
            for text in ["", "a", "", "", "b", ""] {
                assert_eq!(pipe.write(text.as_bytes()).unwrap(), text.len());
            }
        }
        "much at the end" => {
            std::io::stdin().read_to_end(&mut Vec::new()).unwrap();
            std::io::stdout().write_all(&vec![b'x'; 1_000_000]).unwrap();
            std::process::exit(3);
        }
        "last words" => {
            let lines: Vec<_> = std::io::stdin()
                .lock()
                .lines()
                .map(Result::unwrap)
                .collect();
            eprintln!("{}", lines.join(" "));
        }
        "deaf" => {
            start_grandchild();
            live("deaf");
            sleep();
        }
        "leaves one" => start_grandchild(),
        "grandchild" => {
            live("grandchild");
            let stop = Path::new(&std::env::var_os(FILE).unwrap()).join("stop");
            while !stop.exists() {
                std::thread::sleep(Duration::from_millis(20));
            }
        }
        "sleeps" => sleep(),
        "daemon" => play_daemon(),
        "plugin" => play_plugin(),
        other => panic!("no such part: {other}"),
    }
    // nothing more from the test program
    std::process::exit(0);
}

fn play_daemon() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    runtime.block_on(async {
        let mut deaf = command("deaf");
        deaf.stdin_pipe().stdout(Stdout::Pipe);
        let _child = spawner().spawn(&deaf).unwrap();
        live("daemon");
        std::future::pending::<()>().await;
    });
}

fn play_plugin() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    say(&format!("args {args:?}"));
    std::thread::spawn(|| {
        for line in std::io::stdin().lock().lines() {
            say(&format!("told {}", line.unwrap()));
        }
        std::process::exit(0);
    });
    let mut out = std::io::stdout();
    writeln!(
        out,
        "\nCHART test.x '' 'A title' 'things' x test.x line 1 1\nDIMENSION a '' absolute 1 1"
    )
    .unwrap();
    for value in 1.. {
        let chart = format!("BEGIN test.x\nSET a = {value}\nEND\n");
        if out.write_all(chart.as_bytes()).is_err() {
            return;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

#[derive(Default)]
struct Collected(Mutex<Vec<String>>);

impl StderrLog for Collected {
    fn line(&self, line: StderrLine<'_>) {
        let text = format!("{}: {}", line.name, line.text);
        self.0.lock().unwrap().push(text);
    }
}

fn spawner() -> Spawner {
    Spawner::new(Arc::new(Collected::default()), StderrLimits::default()).unwrap()
}

fn command(part: &str) -> Command {
    let mut command = Command::new(std::env::current_exe().unwrap());
    command.args(AS_PART).env(PART, part);
    command
}

fn in_directory(part: &str, directory: &Path) -> Command {
    let mut command = command(part);
    command.env(FILE, directory);
    command
}

const LIMITS: Limits = Limits {
    timeout: Duration::from_secs(60),
    max_output: 4 << 20,
};

async fn run(command: Command) -> Output {
    spawner().run(command, LIMITS).await.unwrap()
}

fn quick() -> Grace {
    Grace {
        eof: Duration::from_millis(500),
        term: Duration::from_secs(5),
    }
}

/// For a child that ends by itself, on a host that is busy.
fn patient() -> Grace {
    Grace {
        eof: Duration::from_secs(30),
        ..quick()
    }
}

fn script(directory: &Path, name: &str, text: &str) -> PathBuf {
    let path = directory.join(name);
    std::fs::write(&path, text).unwrap();
    path
}

#[tokio::test]
async fn arguments_arrive() {
    let args = [
        "a b",
        "",
        r"C:\my dir\",
        r#"say "hi""#,
        r#"\" \\" \"#,
        "*?~",
        "%PATH%",
        "a&b|c",
        "größe 🙂",
        "two\nlines",
    ];
    let mut command = command("arguments");
    command.arg("--").args(args);
    let expected: Vec<_> = args.iter().map(|arg| format!("{arg:?}")).collect();
    assert_eq!(said(&run(command).await.stdout), expected);
}

#[tokio::test]
async fn the_environment_is_that_of_the_command() {
    let mut inherits = command("environment");
    inherits.env("ND_Name", "one").env("nd_name", "größe");
    let all = said(&run(inherits).await.stdout);
    let ours: Vec<_> = all
        .iter()
        .filter(|line| line.to_uppercase().starts_with("ND_NAME="))
        .collect();
    assert_eq!(ours, ["nd_name=größe"]);
    assert!(
        all.iter()
            .any(|line| line.to_uppercase().starts_with("PATH="))
    );

    let mut alone = Command::new(std::env::current_exe().unwrap());
    alone.args(AS_PART).env_clear().env(PART, "environment");
    let mut names: Vec<_> = said(&run(alone).await.stdout)
        .iter()
        .filter_map(|line| Some(line.split_once('=')?.0.to_uppercase()))
        .collect();
    names.sort();
    assert_eq!(names, [PART, "SYSTEMROOT"]);
}

#[test]
fn variables_of_plugins() {
    let env = nd_process::PluginEnv {
        directories: nd_process::Directories {
            run: "c:/Program Files/Netdata/tmp/netdata/".into(),
            ..Default::default()
        },
        tz: ":/etc/localtime".to_owned(),
        ..Default::default()
    };
    let variables = env.variables();
    let get = |name: &str| {
        let found = variables.iter().find(|(have, _)| have == name);
        found.map(|(_, value)| value.to_str().unwrap())
    };
    let run = r"C:\Program Files\Netdata\tmp\netdata";
    assert_eq!(get("NETDATA_RUN_DIR"), Some(run));
    assert_eq!(get("TZ"), None);
    let root = nd_sys::windows::install_root();
    assert_eq!(get("NETDATA_CYGWIN_BASE_PATH"), root);
}

#[tokio::test]
async fn exit_codes_are_told() {
    for (code, exit) in [
        ("0", Exit::Code(0)),
        ("7", Exit::Code(7)),
        ("-1", Exit::Code(-1)),
        // `STILL_ACTIVE`, which a running process has too
        ("259", Exit::Code(259)),
    ] {
        let mut command = command("code");
        // as a filter for names of tests it means nothing
        command.args(["--", code]);
        assert_eq!(run(command).await.ended.exit(), exit);
    }
    let mut crash = command("crash");
    crash.stderr(Stderr::Null);
    assert_eq!(run(crash).await.ended.exit(), Exit::Crashed);

    let missing = spawner().run(Command::new(r"C:\no\such.exe"), LIMITS).await;
    let Err(RunError::Spawn(error)) = missing else {
        panic!("it started");
    };
    assert_eq!(error.kind(), std::io::ErrorKind::NotFound);
}

#[tokio::test]
async fn programs_and_scripts_of_windows() {
    let directory = tempfile::tempdir().unwrap();
    let with_space = directory.path().join("a b");
    std::fs::create_dir(&with_space).unwrap();
    let batch = script(&with_space, "x.cmd", "@echo [%1] [%2] [%3]\r\n@exit 5\r\n");
    let powershell = script(
        &with_space,
        "x.ps1",
        "Write-Output \"[$($args[0])] [$($args[1])] [$($args[2])]\"\r\nexit 5\r\n",
    );
    let args = ["a b", "%PATH%&echo no", r"C:\x\"];
    let plain = r"[a b] [%PATH%&echo no] [C:\x\]";
    // a batch file sees the quotes, also those that keep the `&` from it
    let quoted = r#"["a b"] ["%PATH%&echo no"] ["C:\x\\"]"#;
    for (path, all, words) in [
        (&batch, quoted, r#"["a b"] [c] [d]"#),
        (&powershell, plain, "[a b] [c] [d]"),
    ] {
        let mut command = Command::new(path);
        command.args(args);
        let output = run(command).await;
        let text = String::from_utf8_lossy(&output.stdout);
        assert_eq!(text.trim(), all);
        assert_eq!(output.ended.exit(), Exit::Code(5));

        // as health writes the line of a script: no shell is needed
        let line = format!("exec '{}' 'a b' 'c' 'd'", path.display());
        let output = run(Command::shell(line)).await;
        let text = String::from_utf8_lossy(&output.stdout);
        assert_eq!(text.trim(), words);
    }
    // from PATH, without its extension
    let mut whoami = Command::new("whoami");
    whoami.arg("/?");
    assert!(run(whoami).await.ended.success());
}

const ALL: &[&str] = &[
    "a b",
    "",
    "%PATH%",
    "%",
    "%%",
    "%cd%",
    "^",
    "a^b",
    "a&b",
    "&calc",
    "|",
    "<x",
    ">x",
    "\"",
    "\"&echo HACK",
    "\\\"&echo HACK&\"",
    "a\"b c\"d",
    r"C:\x\",
    r"C:\x y\",
    "!PATH!",
    "(",
    ")",
    ")&(echo HACK",
    "a,b;c=d",
    "*",
    "größe",
    "\u{1}",
    "\t",
    "~",
    "it's",
    "-x",
    "/?",
    "\"%PATH%\"",
    "%~1",
    "%*",
    "\" %PATH% & echo HACK",
    "^\"&echo HACK",
    "\u{a0}",
    "\u{2028}x",
    "\u{85}",
    "\u{ff02}&echo HACK",
    "@x",
    "$x",
    "$(1+1)",
    "-x:y",
    "-5",
    "--",
    "-",
    "-File",
    "–x",
    "-x:$true",
    "`n",
    "a;b",
    "a,b",
    "@(1,2)",
    "\n",
    "\r\n",
    "-?",
    "-Verbose",
];
#[tokio::test]
async fn explore() {
    let directory = tempfile::tempdir().unwrap();
    let me = std::env::current_exe().unwrap();
    let text = format!("@\"{}\" --exact part --nocapture -- %*\r\n", me.display());
    std::fs::create_dir(directory.path().join("100%PATH% & a")).unwrap();
    let batch = script(directory.path(), "x.cmd", &text);
    let odd = script(&directory.path().join("100%PATH% & a"), "y.bat", &text);
    let all = ALL;
    for path in [&batch, &odd] {
        for arg in all {
            let mut command = Command::new(path);
            command.env(PART, "arguments").args(["first", *arg, "last"]);
            match spawner().run(command, LIMITS).await {
                Ok(out) => {
                    let got = said(&out.stdout);
                    let want = ["first", *arg, "last"].map(|a| format!("{a:?}"));
                    if got != want {
                        eprintln!(
                            "BATCH {arg:?}: {:?} {:?}",
                            out.ended,
                            String::from_utf8_lossy(&out.stdout)
                        );
                    }
                }
                Err(e) => eprintln!("BATCH {arg:?}: {e}"),
            }
        }
    }
}
#[tokio::test]
async fn explore_ps() {
    let all = ALL;
    let directory = tempfile::tempdir().unwrap();
    let ps = script(
        directory.path(),
        "a[b] x.ps1",
        "[Console]::OutputEncoding = [Text.Encoding]::UTF8\r\nforeach ($a in $args) { [Console]::Out.Write('<' + $a + '>') }\r\n",
    );
    for group in all.chunks(6) {
        let ps = &ps;
        let runs: Vec<_> = group
            .iter()
            .map(|arg| {
                let arg = *arg;
                let ps = ps.clone();
                tokio::spawn(async move {
                    let mut command = Command::new(&ps);
                    command.args(["first", arg, "last"]);
                    let start = Instant::now();
                    match spawner()
                        .run(
                            command,
                            Limits {
                                timeout: Duration::from_secs(40),
                                ..LIMITS
                            },
                        )
                        .await
                    {
                        Ok(out) => {
                            let got = String::from_utf8_lossy(&out.stdout).into_owned();
                            let got = got.trim_start_matches('\u{feff}');
                            eprintln!(
                                "PS {} {arg:?}: {} {got:?} {:?}",
                                got == format!("<first><{arg}><last>"),
                                out.ended,
                                start.elapsed()
                            );
                        }
                        Err(e) => eprintln!("PS {arg:?}: {e}"),
                    }
                })
            })
            .collect();
        for run in runs {
            run.await.unwrap();
        }
    }
}
#[tokio::test]
async fn explore_length() {
    let directory = tempfile::tempdir().unwrap();
    let me = std::env::current_exe().unwrap();
    let text = format!("@\"{}\" --exact part --nocapture -- %*\r\n", me.display());
    let batch = script(directory.path(), "x.cmd", &text);
    for length in [
        7000, 8000, 8100, 8150, 8180, 8191, 8192, 8300, 9000, 20000, 32000, 33000, 70000,
    ] {
        for arg in ["x".repeat(length), "%".repeat(length / 9)] {
            for (name, path) in [("bat", &batch), ("exe", &me)] {
                let mut command = Command::new(path);
                if name == "exe" {
                    command.args(AS_PART).arg("--");
                }
                command.env(PART, "arguments").arg(&arg);
                let out = spawner().run(command, LIMITS).await;
                let text = match out {
                    Ok(out) => {
                        let ok = said(&out.stdout) == [format!("{arg:?}")]
                            || String::from_utf8_lossy(&out.stdout) == format!("<{arg}>");
                        format!("{} exact {ok} {} bytes", out.ended, out.stdout.len())
                    }
                    Err(e) => format!("{e}"),
                };
                eprintln!("LENGTH {name} {length} {}: {text}", &arg[..1]);
            }
        }
        let mut command = command("environment");
        command.env("ND_LONG", "x".repeat(length));
        match spawner().run(command, LIMITS).await {
            Ok(out) => eprintln!(
                "VARIABLE {length}: {} {}",
                out.ended,
                said(&out.stdout).contains(&format!("ND_LONG={}", "x".repeat(length)))
            ),
            Err(e) => eprintln!("VARIABLE {length}: {e}"),
        }
        let out = spawner()
            .run(
                Command::shell(format!("echo '{}' | wc -c", "x".repeat(length))),
                LIMITS,
            )
            .await;
        eprintln!(
            "SHELL {length}: {:?}",
            out.map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
        );
    }
}

#[tokio::test]
async fn a_write_of_nothing_is_not_the_end() {
    for _ in 0..20 {
        let output = run(command("writes nothing")).await;
        let text = String::from_utf8_lossy(&output.stdout);
        assert!(text.ends_with("ab"), "{text}");
    }
}

/// Skipped where no bash is installed. `NETDATA_CYGWIN_BASE_PATH` can name an installation.
#[tokio::test]
async fn scripts_of_the_shell() {
    let directory = tempfile::tempdir().unwrap();
    let text =
        "#!/usr/bin/env bash\nprintf '[%s]' \"$@\" \"${NETDATA_SHELL_LINE-unset}\"\nexit 5\n";
    let path = script(directory.path(), "it's a.plugin", text);
    let args = ["a b", r"\\server\x", "it's", "*", "$HOME", "two\nlines"];
    let mut command = Command::new(&path);
    command.args(args);
    if let Err(error) = nd_process::shell() {
        let result = spawner().run(command, LIMITS).await;
        let Err(RunError::Spawn(told)) = result else {
            panic!("it ran without a shell");
        };
        assert_eq!(told.to_string(), error.to_string());
        eprintln!("SKIPPED: {error}");
        return;
    }
    let output = run(command).await;
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "[a b][\\\\server\\x][it's][*][$HOME][two\nlines][unset]"
    );
    assert_eq!(output.ended.exit(), Exit::Code(5));

    let mut line = OsString::from("x=$(echo 'a\\\\b' | sort); exec ");
    line.push(nd_process::shell_word(&path));
    line.push(" \"$x\"");
    let output = run(Command::shell(line)).await;
    assert_eq!(String::from_utf8_lossy(&output.stdout), "[a\\\\b][unset]");
}

#[tokio::test]
async fn the_end_of_stdin_is_enough_for_a_polite_child() {
    let log = Arc::new(Collected::default());
    let spawner = Spawner::new(log.clone(), StderrLimits::default()).unwrap();
    let mut command = command("echo");
    command
        .stdin_pipe()
        .stdout(Stdout::Pipe)
        .stderr(Stderr::Log("x".into()));
    let mut child = spawner.spawn(&command).unwrap();
    let stdin = child.stdin.clone().unwrap();
    // more than a pipe holds
    let long = "y".repeat(200_000);
    let write = async {
        stdin.write_all(b"hello\n").await.unwrap();
        stdin.write_all(long.as_bytes()).await.unwrap();
        stdin.write_all(b"\n").await.unwrap();
    };
    let mut stdout = child.stdout.take().unwrap();
    let read = async {
        let mut all = Vec::new();
        while said(&all).len() < 2 || !all.ends_with(b"\n") {
            let count = stdout.read_buf(&mut all).await.unwrap();
            assert!(count > 0, "it ended");
        }
        all
    };
    let ((), all) = tokio::join!(write, read);
    assert_eq!(said(&all), ["hello", &long]);
    let ended = child.stop(Grace::default()).await;
    assert_eq!((ended.exit(), ended.sent), (Exit::Code(0), Sent::Nothing));
    assert_eq!(*log.0.lock().unwrap(), ["x: the end of stdin"]);
    let late = stdin.write_all(b"x").await.unwrap_err();
    assert_eq!(late.kind(), std::io::ErrorKind::BrokenPipe);
}

/// What was written just before is not lost when our end closes: that is how a plugin learns of `QUIT`.
#[tokio::test]
async fn a_child_reads_the_last_words() {
    let log = Arc::new(Collected::default());
    let spawner = Spawner::new(log.clone(), StderrLimits::default()).unwrap();
    let mut command = command("last words");
    command.stdin_pipe().stderr(Stderr::Log("x".into()));
    let child = spawner.spawn(&command).unwrap();
    // it does not read yet
    let stdin = child.stdin.clone().unwrap();
    stdin.write_all(b"one\nQUIT\n").await.unwrap();
    let ended = child.stop(patient()).await;
    assert_eq!((ended.exit(), ended.sent), (Exit::Code(0), Sent::Nothing));
    assert_eq!(*log.0.lock().unwrap(), ["x: one QUIT"]);
}

#[tokio::test]
async fn output_written_while_stopping_is_drained() {
    let mut command = command("much at the end");
    command.stdin_pipe().stdout(Stdout::Pipe);
    let child = spawner().spawn(&command).unwrap();
    let ended = child.stop(patient()).await;
    assert_eq!((ended.exit(), ended.sent), (Exit::Code(3), Sent::Nothing));
}

#[tokio::test]
async fn a_deaf_child_ends_with_all_that_it_started() {
    for dropped in [false, true] {
        let directory = tempfile::tempdir().unwrap();
        let mut command = in_directory("deaf", directory.path());
        command.stdin_pipe().stdout(Stdout::Pipe);
        let child = spawner().spawn(&command).unwrap();
        let files = ["deaf", "grandchild"].map(|name| directory.path().join(name));
        wait_until("both", || files.iter().all(|file| lives(file))).await;
        if dropped {
            drop(child);
        } else {
            let ended = child.stop(quick()).await;
            assert_eq!((ended.exit(), ended.sent), (Exit::Stopped, Sent::Term));
        }
        wait_until("their end", || !files.iter().any(|file| lives(file))).await;
    }
}

/// As when the daemon runs in the job of a service, a container or a session of ssh.
#[tokio::test]
async fn a_daemon_in_a_job_has_jobs_too() {
    let directory = tempfile::tempdir().unwrap();
    let daemon = spawner()
        .start(&in_directory("daemon", directory.path()))
        .await
        .unwrap();
    let files = ["daemon", "deaf", "grandchild"].map(|name| directory.path().join(name));
    wait_until("all three", || files.iter().all(|file| lives(file))).await;
    drop(daemon);
    wait_until("their end", || !files.iter().any(|file| lives(file))).await;
}

/// The test has one thread for all tasks.
#[tokio::test]
async fn a_start_holds_up_no_other_task() {
    let directory = tempfile::tempdir().unwrap();
    let file = directory.path().join("deaf");
    let command = in_directory("deaf", directory.path());
    let spawner = spawner();
    tokio::select! {
        biased;
        _ = spawner.start(&command) => panic!("this task waited for the start"),
        () = std::future::ready(()) => {}
    }
    // nobody has the child
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert!(!lives(&file));
}

#[tokio::test]
async fn what_a_child_leaves_behind() {
    for stays in [false, true] {
        let directory = tempfile::tempdir().unwrap();
        let file = directory.path().join("grandchild");
        let mut command = in_directory("leaves one", directory.path());
        if stays {
            command.keep_background();
        }
        // it holds the stdout of the run, whose end does not wait for it
        assert!(run(command).await.ended.success());
        if stays {
            wait_until("the grandchild", || lives(&file)).await;
            std::fs::write(directory.path().join("stop"), "").unwrap();
        }
        wait_until("its end", || !lives(&file)).await;
    }
}

#[tokio::test]
async fn limits_of_a_run() {
    let limits = Limits {
        timeout: Duration::from_secs(2),
        max_output: 100_000,
    };
    let late = spawner().run(command("sleeps"), limits).await;
    assert!(matches!(late, Err(RunError::Deadline)));
    let much = spawner().run(command("much at the end"), limits).await;
    assert!(matches!(much, Err(RunError::TooLong)));
}

/// A child that caught a pipe of another would keep it open.
#[tokio::test(flavor = "multi_thread")]
async fn children_that_start_at_once_do_not_hold_the_pipes_of_others() {
    let spawner = spawner();
    let starts: Vec<_> = (0..40)
        .map(|number| {
            let spawner = spawner.clone();
            tokio::spawn(async move {
                let stays = number % 2 == 0;
                let mut command = command(if stays { "sleeps" } else { "arguments" });
                command.stdout(Stdout::Pipe);
                let mut child = spawner.spawn(&command).unwrap();
                if !stays {
                    let mut all = Vec::new();
                    let mut stdout = child.stdout.take().unwrap();
                    let read = stdout.read_to_end(&mut all);
                    tokio::time::timeout(Duration::from_secs(60), read)
                        .await
                        .expect("somebody holds the pipe")
                        .unwrap();
                }
                child
            })
        })
        .collect();
    let mut children = Vec::new();
    for start in starts {
        children.push(start.await.unwrap());
    }
}

#[tokio::test]
async fn a_thousand_starts_leak_no_handle() {
    let spawner = spawner();
    let once = || async {
        let mut command = command("code");
        command
            .args(["--", "0"])
            .stdin_pipe()
            .stderr(Stderr::Log("x".into()));
        let output = spawner.run(command, LIMITS).await.unwrap();
        assert!(output.ended.success());
    };
    for _ in 0..20 {
        once().await;
    }
    let before = nd_sys::open_files().unwrap();
    for _ in 0..1000 {
        once().await;
    }
    let after = nd_sys::open_files().unwrap();
    eprintln!("handles: {before} before, {after} after 1000 starts");
    // other tests run beside this one
    assert!(after < before + 200, "{before} before, {after} after");
}

#[tokio::test]
async fn a_daemon_that_is_killed_leaves_no_child() {
    let directory = tempfile::tempdir().unwrap();
    // not by our own code, whose job would end them all
    let mut daemon = std::process::Command::new(std::env::current_exe().unwrap())
        .args(AS_PART)
        .env(PART, "daemon")
        .env(FILE, directory.path())
        .stdout(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let files = ["daemon", "deaf", "grandchild"].map(|name| directory.path().join(name));
    wait_until("all three", || files.iter().all(|file| lives(file))).await;
    // `TerminateProcess`: nothing of it runs after this
    daemon.kill().unwrap();
    daemon.wait().unwrap();
    wait_until("the end of its children", || {
        !files.iter().any(|file| lives(file))
    })
    .await;
}

struct Options;

impl PluginConfig for Options {
    fn exists(&self, _: &str, _: &str) -> bool {
        false
    }
    fn boolean(&self, _: &str, _: &str, default: bool) -> bool {
        default
    }
    fn seconds(&self, _: &str, _: &str, _: u32) -> u32 {
        1
    }
    fn text(&self, section: &str, name: &str, default: &str) -> String {
        if (section, name) == ("plugin:test.d", "command options") {
            return r#"part --exact --nocapture "C:\a b\""#.to_owned();
        }
        default.to_owned()
    }
}

#[derive(Default)]
struct Seen(Mutex<Vec<String>>);

impl Handler for Seen {
    async fn serve(&self, plugin: &Plugin, lines: &mut Lines, stdin: &Stdin) -> Report {
        assert_eq!(plugin.name, "test.d");
        stdin.write_all(b"HELLO\n").await.unwrap();
        let mut collections = 0;
        while let Some(line) = lines.next().await {
            let line = String::from_utf8_lossy(line).trim_end().to_owned();
            collections += u64::from(line == "END");
            self.0.lock().unwrap().push(line);
        }
        Report {
            collections,
            end: End::Closed,
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_plugin_sends_charts() {
    let directory = tempfile::tempdir().unwrap();
    let plugins = directory.path().join("plugins d");
    std::fs::create_dir(&plugins).unwrap();
    let program = std::env::current_exe().unwrap();
    std::fs::copy(program, plugins.join("test.d.plugin.exe")).unwrap();
    let seen = Arc::new(Seen::default());
    let supervisor = Supervisor::start(
        spawner(),
        Arc::new(Options),
        Settings {
            directories: vec![plugins],
            scan_every: Duration::from_secs(60),
            update_every: 1,
            ipmi_by_default: false,
            environment: vec![(PART.to_owned(), "plugin".into())],
        },
        seen.clone(),
    );
    let count = |line: &str| {
        let lines = seen.0.lock().unwrap();
        lines.iter().filter(|have| *have == line).count()
    };
    wait_until("charts", || count("END") >= 5).await;
    let args = r#"SAYS args ["1", "part", "--exact", "--nocapture", "C:\\a b\\"]"#;
    assert_eq!(count(args), 1);
    assert_eq!(count("DIMENSION a '' absolute 1 1"), 1);
    assert_eq!(count("SAYS told HELLO"), 1);

    let asked = Instant::now();
    supervisor.shutdown().await;
    // it ended by itself: the time until its job is ended is three seconds
    assert!(
        asked.elapsed() < Duration::from_secs(3),
        "{:?}",
        asked.elapsed()
    );
}
