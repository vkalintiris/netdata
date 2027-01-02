// SPDX-License-Identifier: GPL-3.0-or-later
//! The plugin that the tests in `tests/it` start. It is never installed. It is a program of its own, since `run` has to find
//! the arguments, the environment and the stdout of a plugin, and the runner of tests has arguments and output of its own.
//! An argument says what to be.

#[cfg(windows)]
use std::process::{Command, Stdio};
use std::time::Duration;

use nd_plugin::*;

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

fn main() {
    run(&ABOUT, |mut plugin| {
        let mut role = String::new();
        plugin.arguments(|argument, more| {
            if argument == "as" {
                role = more.next().ok_or("needs a name")?;
            }
            Ok(argument == "as")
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
                plugin.output.send(b"\n");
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
    let open = nd_sys::unix::open_descriptors().len();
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
