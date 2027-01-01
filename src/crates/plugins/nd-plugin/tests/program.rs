// SPDX-License-Identifier: GPL-3.0-or-later
//! A whole plugin, from its start to its end. This program starts itself: with an argument it is the plugin, without it is
//! the test, which plays the daemon.

use std::{
    io::{BufRead, BufReader, Read, Write},
    process::{Child, ChildStdin, Command, Stdio},
    sync::mpsc,
    time::{Duration, Instant},
};

use nd_plugin::*;
use nd_plugin_test::TestDaemon;

const ABOUT: About = About {
    name: "test.plugin",
    summary: "A plugin for the test",
    options: "  as NAME                 what to be\n",
    ..About::DEFAULT
};

const MODULE: ModuleDef<Number> = ModuleDef::new("test.plugin", "ticks", Start::Module(start));
/// Its charts say another plugin, as those of the sensors in debugfs.plugin.
const RENAMED: ModuleDef<Number> = ModuleDef::new("test", "ticks", Start::Module(start));
const NOTHING: ModuleDef<Number> = ModuleDef::new(
    "test.plugin",
    "nothing",
    Start::Module(|_| Err(Failure::disable("not here"))),
);

/// Collects once, and then its server is gone.
const LOST: ModuleDef<Number> = ModuleDef::new(
    "test.plugin",
    "lost",
    Start::Module(|env| {
        Ok(Box::new(Lost(Ticks {
            env: env.clone(),
            charts: env.table(&CHARTS).charts(Instance::default()),
        })))
    }),
);

struct Lost(Ticks);

impl Module for Lost {
    fn collect(&mut self, cx: &Cx<'_>) -> Result<(), Failure> {
        if self.0.env.shared().get() > 0 {
            return Err(Failure::end("the server is gone"));
        }
        self.0.collect(cx)
    }
}

/// Has to begin anew before it collected anything.
const AGAIN: ModuleDef<Number> = ModuleDef::new(
    "test.plugin",
    "again",
    Start::Module(|_| Err(Failure::End(Ending::again("from the start")))),
);

/// Hangs at its first call, on a thread of its own.
const STUCK: ModuleDef<Number> = ModuleDef {
    patience: 1,
    thread: "STUCK",
    ..ModuleDef::new(
        "test.plugin",
        "stuck",
        Start::Module(|_| Ok(Box::new(Stuck))),
    )
};
/// Hangs at its start.
const STUCK_START: ModuleDef<Number> = ModuleDef {
    patience: 1,
    ..ModuleDef::new("test.plugin", "stuck start", Start::Module(|_| hang()))
};

struct Stuck;

fn hang() -> ! {
    loop {
        std::thread::sleep(Duration::from_secs(1000));
    }
}

impl Module for Stuck {
    fn collect(&mut self, _: &Cx<'_>) -> Result<(), Failure> {
        hang()
    }
}

static CHARTS: [ChartDef<u64>; 1] = [ChartDef {
    type_id: "test",
    id: "ticks",
    family: "ticks",
    title: "Ticks",
    units: "ticks",
    priority: 1,
    dims: &[dim("ticks").absolute(|ticks| (*ticks).into())],
    ..ChartDef::LINE
}];

struct Ticks {
    env: Env<Number>,
    charts: Charts<u64>,
}

fn start(env: &Env<Number>) -> Result<Box<dyn Module>, Failure> {
    Ok(Box::new(Ticks {
        env: env.clone(),
        charts: env.table(&CHARTS).charts(Instance::default()),
    }))
}

impl Module for Ticks {
    fn collect(&mut self, cx: &Cx<'_>) -> Result<(), Failure> {
        // a library that prints does no harm
        println!("noise");
        let ticks = self.env.shared().get() + 1;
        self.env.shared().set(ticks);
        self.charts.update(cx, &ticks);
        Ok(())
    }
}

fn plugin() -> ! {
    run(&ABOUT, |mut plugin| {
        let mut role = String::new();
        plugin.arguments(|argument, more| {
            if argument == "as" {
                role = more.next().ok_or("needs a name")?;
            }
            Ok(argument == "as" || argument == "--plugin")
        })?;
        let functions = |setup: &std::sync::Arc<Setup<Number>>| {
            let setup = setup.clone();
            Functions {
                workers: 2,
                all: vec![
                    Function::new("count", "What's in \"ticks\"", move |call| {
                        let words = call.arguments.join("+");
                        Answer::json(format!("{{\"{words}\":{}}}", setup.shared.get()), 0)
                    }),
                    Function::new("slow", "Works until nobody waits", |call| {
                        while !call.is_over() {
                            call.progress(1, 10);
                            // it sees the end of its time before the timer that answers for it
                            std::thread::sleep(Duration::from_micros(50));
                        }
                        Answer::json("{}", 0)
                    }),
                    Function::new("stuck", "Never returns", |_| hang()),
                    Function::new("broken", "Has a bug", |_| panic!("a bug")),
                ],
            }
        };
        match role.as_str() {
            "environment" => {
                assert_eq!(plugin.environment.get("SECRET"), None);
                assert_eq!(plugin.environment.get("NETDATA_X"), Some("1"));
                nothing_else_is_left();
                Ok(())
            }
            "collector" => plugin.collect(&[MODULE], Number::default()),
            "renamed" => plugin.collect(&[RENAMED], Number::default()),
            "restarted" => {
                plugin.about.restart_after = Some(Duration::from_millis(10));
                plugin.collect(&[MODULE], Number::default())
            }
            "lost" => plugin.collect_and_answer(&[LOST, MODULE], Number::default(), functions),
            // MODULE has to wait for the one that hangs on its thread
            "stuck" => plugin.collect(&[STUCK, STUCK_START, MODULE], Number::default()),
            "half stuck" => plugin.collect(&[STUCK, MODULE], Number::default()),
            "wait" => {
                std::thread::sleep(Duration::from_secs(1000));
                Ok(())
            }
            "flood" => {
                // the pipe is full, and nobody reads
                plugin.output.send(&vec![b'\n'; 1 << 20]);
                Ok(())
            }
            "again" => plugin.collect(&[AGAIN], Number::default()),
            "disabled" => plugin.collect(&[NOTHING], Number::default()),
            "functions" => plugin.collect_and_answer(&[MODULE], Number::default(), functions),
            "idle" => plugin.collect_and_answer(&[], Number::default(), functions),
            role => {
                let size = role
                    .strip_prefix("full ")
                    .and_then(|size| size.parse().ok());
                let size = size.ok_or(End::failed("no such role"))?;
                // there is no room for `DISABLE`, and nobody reads
                plugin.output.send(&vec![b'\n'; size]);
                Err(End::disable("not here"))
            }
        }
    })
}

#[cfg(unix)]
fn nothing_else_is_left() {
    assert_eq!(std::env::vars_os().count(), 0);
    let open = std::fs::read_dir("/proc/self/fd").map_or(0, Iterator::count);
    assert!(open < 12, "{open} descriptors");
}

/// A program that is started reads nothing of the daemon, and what it prints does not go there.
#[cfg(windows)]
fn nothing_else_is_left() {
    let sorted = Command::new("sort")
        .stdin(Stdio::inherit())
        .output()
        .unwrap();
    assert_eq!(sorted.stdout, b"");
    let status = Command::new("cmd")
        .args(["/c", "echo noise"])
        .status()
        .unwrap();
    assert!(status.success());
}

/// The plugin, as the daemon has it.
struct Daemon {
    child: Child,
    stdin: Option<ChildStdin>,
    /// What the real one says to each line.
    real: TestDaemon,
    lines: mpsc::Receiver<String>,
    errors: mpsc::Receiver<String>,
}

/// What a test waits for anything.
const LONGEST: Duration = Duration::from_secs(20);

fn spawn(arguments: &[&str]) -> Daemon {
    let mut child = Command::new(std::env::current_exe().unwrap())
        .arg("--plugin")
        .args(arguments)
        .env("SECRET", "x")
        .env("NETDATA_X", "1")
        .env("NETDATA_LOG_METHOD", "stderr")
        .env("NETDATA_LOG_FORMAT", "logfmt")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let (to, lines) = mpsc::channel();
    let stdout = BufReader::new(child.stdout.take().unwrap());
    std::thread::spawn(move || {
        // by hand, so that a carriage return that should not be there stays
        for line in stdout.split(b'\n').map_while(Result::ok) {
            let line = String::from_utf8_lossy(&line).into_owned();
            assert!(!line.ends_with('\r'), "{line:?}");
            if to.send(line).is_err() {
                return;
            }
        }
    });
    let (to, errors) = mpsc::channel();
    let mut stderr = child.stderr.take().unwrap();
    std::thread::spawn(move || {
        let mut text = String::new();
        let _ = stderr.read_to_string(&mut text);
        let _ = to.send(text);
    });
    Daemon {
        stdin: child.stdin.take(),
        real: TestDaemon::new(),
        child,
        lines,
        errors,
    }
}

impl Daemon {
    fn say(&mut self, text: &str) {
        let stdin = self.stdin.as_mut().unwrap();
        stdin.write_all(text.as_bytes()).unwrap();
        stdin.flush().unwrap();
    }
    /// The lines up to the first one with `text`.
    fn until(&self, text: &str) -> Vec<String> {
        let end = Instant::now() + LONGEST;
        let mut seen = Vec::new();
        loop {
            let line = self
                .lines
                .recv_timeout(end.saturating_duration_since(Instant::now()))
                .unwrap_or_else(|_| panic!("no {text} after {seen:#?}"));
            assert_ne!(line, "noise");
            self.real.line(&line).unwrap();
            let found = line.contains(text);
            seen.push(line);
            if found {
                return seen;
            }
        }
    }
    /// The exit status, the lines that were left, and what it logged.
    fn end(mut self) -> (Option<i32>, Vec<String>, String) {
        let until = Instant::now() + LONGEST;
        let status = loop {
            if let Some(status) = self.child.try_wait().unwrap() {
                break status;
            }
            if Instant::now() > until {
                let _ = self.child.kill();
                panic!("it does not end");
            }
            std::thread::sleep(Duration::from_millis(5));
        };
        let errors = self.errors.recv_timeout(LONGEST).unwrap();
        let lines: Vec<String> = self.lines.iter().collect();
        for line in lines.iter().filter(|line| *line != "DISABLE") {
            if status.success() && !line.starts_with("test.plugin v") {
                self.real.line(line).unwrap();
            }
        }
        (status.code(), lines, errors)
    }
}

fn arguments() {
    let (code, lines, _) = spawn(&["--version"]).end();
    assert_eq!((code, lines.len()), (Some(0), 1));
    assert!(lines[0].starts_with("test.plugin v"));

    for word in ["-h", "--help", "help"] {
        let (code, lines, errors) = spawn(&[word]).end();
        assert_eq!((code, lines.len()), (Some(0), 0));
        assert!(errors.contains("COLLECTION_FREQUENCY") && errors.contains("as NAME"));
    }

    let (code, _, errors) = spawn(&["nonsense"]).end();
    assert_eq!(code, Some(1));
    assert!(errors.contains("cannot understand 'nonsense'"), "{errors}");
}

fn nothing_of_the_caller_stays() {
    let (code, _, errors) = spawn(&["as", "environment"]).end();
    assert_eq!(code, Some(0), "{errors}");
}

fn it_collects_until_it_is_told_to_quit() {
    let mut daemon = spawn(&["1", "as", "collector"]);
    let first = daemon.until("END");
    assert!(first[0].starts_with("CHART \"test.ticks\""), "{first:?}");
    assert!(first.contains(&"SET \"ticks\" = 1".to_owned()));
    assert_eq!(daemon.until("END").len(), 3);
    daemon.say("QUIT\n");
    let (code, _, errors) = daemon.end();
    assert_eq!(code, Some(0));
    assert!(errors.contains("noise"), "stdout of libraries is stderr");
    assert!(errors.contains("source=collector"), "{errors}");
}

fn charts_may_say_another_plugin() {
    let mut daemon = spawn(&["1", "as", "renamed"]);
    let first = daemon.until("END");
    assert!(first[0].contains("\"test\" \"ticks\""), "{first:?}");
    daemon.say("QUIT\n");
    assert_eq!(daemon.end().0, Some(0));
}

#[cfg(unix)]
fn it_ends_by_a_signal_and_not_by_a_closed_stdin() {
    let mut daemon = spawn(&["1", "as", "collector"]);
    daemon.stdin = None;
    daemon.until("END");
    daemon.until("END");
    let pid = nix::unistd::Pid::from_raw(i32::try_from(daemon.child.id()).unwrap());
    nix::sys::signal::kill(pid, nix::sys::signal::Signal::SIGTERM).unwrap();
    assert_eq!(daemon.end().0, Some(0));
}

/// There are no signals.
#[cfg(windows)]
fn it_ends_by_a_closed_stdin() {
    let mut daemon = spawn(&["1", "as", "collector"]);
    daemon.until("END");
    daemon.stdin = None;
    let (code, _, errors) = daemon.end();
    assert_eq!(code, Some(0), "{errors}");

    // by hand, with nothing to read, it goes on
    let mut child = Command::new(std::env::current_exe().unwrap())
        .args(["--plugin", "1", "as", "collector"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    std::thread::sleep(Duration::from_secs(1));
    let status = child.try_wait().unwrap();
    child.kill().unwrap();
    child.wait().unwrap();
    assert_eq!(status, None);
}

fn it_ends_without_a_reader() {
    let mut daemon = spawn(&["1", "as", "collector"]);
    daemon.until("END");
    // the thread that reads returns, and closes the pipe
    daemon.lines = mpsc::channel().1;
    assert_eq!(daemon.end().0, Some(0));
}

fn it_ends_by_itself() {
    assert_eq!(spawn(&["as", "restarted"]).end().0, Some(0));
    let (code, lines, errors) = spawn(&["as", "disabled"]).end();
    assert_eq!((code, &*lines), (Some(1), &["DISABLE".to_owned()][..]));
    assert!(
        errors.contains("nothing to collect here (nothing: not here)"),
        "{errors}"
    );
    let (code, lines, errors) = spawn(&["as", "again"]).end();
    assert_eq!((code, lines.len()), (Some(0), 0), "{lines:?}");
    assert!(errors.contains("from the start"), "{errors}");
}

fn a_module_can_end_the_program() {
    let (code, lines, errors) = spawn(&["1", "as", "lost"]).end();
    assert_eq!(code, Some(1));
    assert!(!lines.contains(&"DISABLE".to_owned()), "{lines:?}");
    let first = "SET \"ticks\" = 1".to_owned();
    assert!(lines.contains(&first), "{lines:?}");
    assert!(errors.contains("the server is gone"), "{errors}");
}

fn modules_that_hang() {
    let (code, lines, errors) = spawn(&["1", "as", "stuck"]).end();
    assert_eq!((code, lines.len()), (Some(1), 0), "{lines:?}");
    assert!(errors.contains("the module stuck is stuck"), "{errors}");
    assert!(
        errors.contains("the module stuck start is stuck"),
        "{errors}"
    );
    assert!(errors.contains("nothing works any more"), "{errors}");

    // one alone does not end it
    let mut daemon = spawn(&["1", "as", "half stuck"]);
    for _ in 0..5 {
        daemon.until("END");
    }
    daemon.say("QUIT\n");
    let (code, _, errors) = daemon.end();
    assert_eq!(code, Some(0));
    let reports = errors.matches("the module stuck is stuck").count();
    assert_eq!(reports, 1, "{errors}");
}

fn functions() {
    let mut daemon = spawn(&["1", "as", "functions"]);
    // in any order
    let declared: Vec<String> = (0..4)
        .filter_map(|_| daemon.until("FUNCTION GLOBAL").pop())
        .collect();
    let count = declared.iter().find(|line| line.contains("\"count\""));
    assert!(
        count
            .unwrap()
            .starts_with("FUNCTION GLOBAL \"count\" 60 \"What's in 'ticks'\" \"top\" 0x13 100 0"),
        "{declared:?}"
    );

    daemon.say("FUNCTION aaa 10 \"count a b\" 0x13 \"me\"\n");
    let result = daemon.until("FUNCTION_RESULT_END").join("\n");
    assert!(
        result.contains("FUNCTION_RESULT_BEGIN aaa 200 application/json"),
        "{result}"
    );
    assert!(result.contains("{\"a+b\":"), "{result}");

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
    daemon.say("FUNCTION eee 10 \"broken\" 0x13 \"me\"\n");
    daemon.until("FUNCTION_RESULT_BEGIN eee 500");
    daemon.say("FUNCTION fff 10 \"unknown\" 0x13 \"me\"\n");
    daemon.until("FUNCTION_RESULT_BEGIN fff 404");

    // one that is under way does not hold up the end
    daemon.say("FUNCTION ggg 100 \"slow\" 0x13 \"me\"\nQUIT\n");
    let (code, lines, errors) = daemon.end();
    assert_eq!(code, Some(0), "{errors}");
    assert!(
        lines.iter().any(|line| line.contains("ggg 499")),
        "{lines:?}"
    );
}

fn functions_that_hang() {
    let mut daemon = spawn(&["as", "idle"]);
    // both workers
    daemon.say("FUNCTION aaa 1 \"stuck\" 0x13 \"me\"\nFUNCTION bbb 1 \"stuck\" 0x13 \"me\"\n");
    daemon.until(" 504 ");
    daemon.until(" 504 ");
    daemon.say("FUNCTION ccc 15 \"count\" 0x13 \"me\"\n");
    daemon.until("FUNCTION_RESULT_BEGIN ccc 200");
    daemon.say("FUNCTION ddd 1 \"stuck\" 0x13 \"me\"\n");
    daemon.until("FUNCTION_RESULT_BEGIN ddd 504");
    // they do not hold up the end
    daemon.say("QUIT\n");
    let (code, _, errors) = daemon.end();
    assert_eq!(code, Some(0));
    assert!(errors.contains("the Function stuck is stuck"), "{errors}");
}

/// Only a signal can be sent to one that does not read; on Windows the daemon ends the job.
#[cfg(windows)]
fn it_ends_when_something_hangs() {}

/// Whatever the body or the pipe does, a signal ends it.
#[cfg(unix)]
fn it_ends_when_something_hangs() {
    for role in ["wait", "flood"] {
        let mut child = Command::new(std::env::current_exe().unwrap())
            .args(["--plugin", "as", role])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        std::thread::sleep(Duration::from_millis(500));
        assert!(child.try_wait().unwrap().is_none(), "{role}");
        let pid = nix::unistd::Pid::from_raw(i32::try_from(child.id()).unwrap());
        nix::sys::signal::kill(pid, nix::sys::signal::Signal::SIGTERM).unwrap();
        let start = Instant::now();
        let status = loop {
            if let Some(status) = child.try_wait().unwrap() {
                break status;
            }
            if start.elapsed() > LONGEST {
                let _ = child.kill();
                panic!("{role}: it does not end");
            }
            std::thread::sleep(Duration::from_millis(5));
        };
        assert_eq!(status.code(), Some(0), "{role}");
    }
}

/// The last word to the daemon does not hold up the end.
#[cfg(not(target_os = "linux"))]
fn it_ends_when_nobody_reads_why() {
    // only Linux tells what fits into a pipe
}

/// The last word to the daemon does not hold up the end.
#[cfg(target_os = "linux")]
fn it_ends_when_nobody_reads_why() {
    let (reader, writer) = std::io::pipe().unwrap();
    let size = nix::fcntl::fcntl(&writer, nix::fcntl::FcntlArg::F_GETPIPE_SZ).unwrap();
    let mut child = Command::new(std::env::current_exe().unwrap())
        .args(["--plugin", "as", &format!("full {size}")])
        .stdin(Stdio::null())
        .stdout(writer)
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let start = Instant::now();
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break status;
        }
        if start.elapsed() > LONGEST {
            let _ = child.kill();
            panic!("it does not end");
        }
        std::thread::sleep(Duration::from_millis(5));
    };
    assert_eq!(status.code(), Some(1));
    drop(reader);
}

fn only_functions() {
    let mut daemon = spawn(&["as", "idle"]);
    for _ in 0..4 {
        daemon.until("FUNCTION GLOBAL");
    }
    daemon.say("FUNCTION aaa 10 \"count\" 0x13 \"me\"\n");
    daemon.until("FUNCTION_RESULT_BEGIN aaa 200");
    daemon.stdin = None;
    assert_eq!(daemon.end().0, Some(0));
}

fn main() {
    if std::env::args().nth(1).as_deref() == Some("--plugin") {
        plugin();
    }
    let tests: &[(&str, fn())] = &[
        ("arguments", arguments),
        ("nothing of the caller stays", nothing_of_the_caller_stays),
        ("quit", it_collects_until_it_is_told_to_quit),
        #[cfg(unix)]
        ("signal", it_ends_by_a_signal_and_not_by_a_closed_stdin),
        #[cfg(windows)]
        ("closed stdin", it_ends_by_a_closed_stdin),
        ("another plugin", charts_may_say_another_plugin),
        ("no reader", it_ends_without_a_reader),
        ("ends by itself", it_ends_by_itself),
        ("a module ends it", a_module_can_end_the_program),
        ("modules that hang", modules_that_hang),
        ("functions", functions),
        ("only functions", only_functions),
        ("functions that hang", functions_that_hang),
        ("something hangs", it_ends_when_something_hangs),
        ("nobody reads why", it_ends_when_nobody_reads_why),
    ];
    for (name, test) in tests {
        test();
        println!("test {name} ... ok");
    }
}
