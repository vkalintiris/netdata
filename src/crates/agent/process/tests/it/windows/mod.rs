// SPDX-License-Identifier: GPL-3.0-or-later
//! Real processes on Windows. The children are this program again, see [`child`].

mod child;

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use nd_process::plugins::{
    End, Handler, Lines, Plugin, PluginConfig, Report, Settings, Supervisor,
};
use nd_process::{
    Command, Exit, Grace, Limits, Output, RunError, Sent, Spawner, Stderr, StderrLimits,
    StderrLine, StderrLog, Stdin, Stdout,
};
use nd_test::{LIMIT, Running, wait_until_async};
use tokio::io::AsyncReadExt as _;

use child::{DIRECTORY, ENDED, command, in_directory, lives, said};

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

const LIMITS: Limits = Limits {
    timeout: LIMIT,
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
    let (variable, part) = child::variable("environment");
    alone
        .args(child::arguments())
        .env_clear()
        .env(&variable, part);
    let mut names: Vec<_> = said(&run(alone).await.stdout)
        .iter()
        .filter_map(|line| Some(line.split_once('=')?.0.to_uppercase()))
        .collect();
    names.sort();
    assert_eq!(names, [&*variable, "SYSTEMROOT"]);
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

        // as the alerts write the line of a script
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

/// Each one in the middle, so that one that becomes two or none is seen. The batch file hands them on to a program.
#[tokio::test]
async fn arguments_go_through_a_batch_file_and_run_nothing() {
    let directory = tempfile::tempdir().unwrap();
    // a name with what `cmd.exe` would replace
    let odd = directory.path().join("100%PATH% & a");
    std::fs::create_dir(&odd).unwrap();
    let me = std::env::current_exe().unwrap();
    let text = format!(
        "@\"{}\" {} -- %*\r\n",
        me.display(),
        child::arguments().join(" ")
    );
    let batch = script(&odd, "x.bat", &text);
    // Windows opens it without the dot, and it is a batch file still
    let batch = PathBuf::from(format!("{}.", batch.display()));
    for arg in [
        "",
        "a b",
        "größe",
        "%",
        "%PATH%",
        "\"%PATH%\"",
        "%~1",
        "!PATH!",
        "^",
        "a&b",
        "|",
        ">x",
        ")&(echo no",
        "\"",
        "\"&echo no",
        "^\"&echo no",
        "\\\"&echo no&\"",
        "\" %PATH% & echo no",
        "a,b;c=d",
        "\t",
        r"C:\x y\",
        "/?",
    ] {
        let mut command = Command::new(&batch);
        let (variable, part) = child::variable("arguments");
        command.env(variable, part).args(["first", arg, "last"]);
        let expected = ["first", arg, "last"].map(|arg| format!("{arg:?}"));
        assert_eq!(said(&run(command).await.stdout), expected);
    }
    let mut command = Command::new(&batch);
    command.arg("two\nlines");
    let Err(RunError::Spawn(error)) = spawner().run(command, LIMITS).await else {
        panic!("it started");
    };
    assert!(error.to_string().contains("end of line"), "{error}");
}

#[tokio::test]
async fn scripts_of_unix_are_refused() {
    let directory = tempfile::tempdir().unwrap();
    let plugin = script(directory.path(), "x.plugin", "#!/usr/bin/env bash\n");
    let notify = script(directory.path(), "notify.sh", "echo\n");
    // also where a program has the name without the extension
    script(directory.path(), "send.exe", "");
    let send = directory.path().join("send");
    let line = |path: &Path| Command::shell(format!("exec '{}' 'a b'", path.display()));
    for command in [
        Command::new(&plugin),
        Command::new(&notify),
        line(&notify),
        line(&send),
    ] {
        let Err(RunError::Spawn(error)) = spawner().run(command, LIMITS).await else {
            panic!("it started");
        };
        assert_eq!(error.kind(), std::io::ErrorKind::InvalidInput);
        assert!(
            error.to_string().contains("no script of Windows"),
            "{error}"
        );
    }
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
        wait_until_async("both", || files.iter().all(|file| lives(file))).await;
        if dropped {
            drop(child);
        } else {
            let ended = child.stop(quick()).await;
            assert_eq!((ended.exit(), ended.sent), (Exit::Stopped, Sent::Term));
        }
        wait_until_async("their end", || !files.iter().any(|file| lives(file))).await;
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
    wait_until_async("all three", || files.iter().all(|file| lives(file))).await;
    drop(daemon);
    wait_until_async("their end", || !files.iter().any(|file| lives(file))).await;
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
    // nobody has the child; time in which a fault would show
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
            wait_until_async("the grandchild", || lives(&file)).await;
            std::fs::write(directory.path().join("stop"), "").unwrap();
        }
        wait_until_async("its end", || !lives(&file)).await;
    }
}

#[tokio::test]
async fn limits_of_a_run() {
    let short = Limits {
        timeout: Duration::from_secs(2),
        ..LIMITS
    };
    let late = spawner().run(command("sleeps"), short).await;
    assert!(matches!(late, Err(RunError::Deadline)));
    let small = Limits {
        max_output: 100_000,
        ..LIMITS
    };
    let much = spawner().run(command("much at the end"), small).await;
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
                    tokio::time::timeout(LIMIT, read)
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

#[test]
fn a_thousand_starts_leak_no_handle() {
    async fn start(spawner: &Spawner, times: usize) -> u64 {
        for _ in 0..times {
            let mut command = command("code");
            command
                .args(["--", "0"])
                .stdin_pipe()
                .stderr(Stderr::Log("x".into()));
            let output = spawner.run(command, LIMITS).await.unwrap();
            assert!(output.ended.success());
        }
        nd_sys::open_files().unwrap()
    }
    nd_test::alone!(|| {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        runtime.block_on(async {
            let spawner = spawner();
            let before = start(&spawner, 20).await;
            let after = start(&spawner, 1000).await;
            // the runtime may open some of its own
            assert!(after < before + 200, "{before} before, {after} after");
        });
    });
}

#[tokio::test]
async fn a_daemon_that_is_killed_leaves_no_child() {
    let directory = tempfile::tempdir().unwrap();
    // not by our own code, whose job would end them all
    let mut daemon = Running::start(
        child::not_by_us("daemon")
            .env(DIRECTORY, directory.path())
            .stdout(std::process::Stdio::null()),
    );
    let files = ["daemon", "deaf", "grandchild"].map(|name| directory.path().join(name));
    wait_until_async("all three", || files.iter().all(|file| lives(file))).await;
    // `TerminateProcess`: nothing of it runs after this
    daemon.kill().unwrap();
    daemon.end();
    wait_until_async("the end of its children", || {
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
            return format!(r#"{} "C:\a b\""#, child::arguments().join(" "));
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
            environment: vec![
                child::variable("plugin"),
                (DIRECTORY.to_owned(), directory.path().into()),
            ],
        },
        seen.clone(),
    );
    let count = |line: &str| {
        let lines = seen.0.lock().unwrap();
        lines.iter().filter(|have| *have == line).count()
    };
    wait_until_async("charts", || count("END") >= 5).await;
    let mut args = vec!["1".to_owned()];
    args.extend(child::arguments());
    args.push(r"C:\a b\".to_owned());
    assert_eq!(count(&format!("SAYS args {args:?}")), 1);
    assert_eq!(count("DIMENSION a '' absolute 1 1"), 1);
    assert_eq!(count("SAYS told HELLO"), 1);

    supervisor.shutdown().await;
    let ended = directory.path().join(ENDED);
    assert!(ended.exists(), "it was ended and did not end by itself");
}
