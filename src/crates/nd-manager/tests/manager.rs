// SPDX-License-Identifier: GPL-3.0-or-later

//! End-to-end checks of the commands and of the service that runs the active release. They need root and own the
//! directories of the manager, so `run-manager.sh` runs them in a container; a plain `cargo test` says so and runs none.
//!
//! The one binary plays every part: the driver, nd-manager with keys and times of the test, and the process that kills
//! it at a chosen step. The Agent is a shell script that behaves as its release or the test says.

use nd_manager::package::{Package, Program, Timing};
use nd_release::KeyRing;
use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::process::ExitCode;
use std::time::Duration;

#[path = "manager/commands.rs"]
mod commands;
#[path = "manager/crashes.rs"]
mod crashes;
#[path = "manager/downloads.rs"]
mod downloads;
#[path = "manager/migrate.rs"]
mod migrate;
#[path = "manager/registry.rs"]
mod registry;
#[path = "manager/releases.rs"]
mod releases;
#[path = "manager/service.rs"]
mod service;
#[path = "manager/static_agent.rs"]
mod static_agent;
#[path = "manager/stuck.rs"]
mod stuck;
#[path = "manager/system.rs"]
mod system;
#[path = "manager/trace.rs"]
mod trace;

/// Everything of the test that is not where the manager has its files.
const HOME: &str = "/opt/t";

type Test = (&'static str, fn());

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().collect();
    match args.get(1).map(String::as_str) {
        Some("nd-manager") => {
            let code = nd_manager::cli::main(package(), args.into_iter().skip(2));
            std::process::exit(code);
        }
        Some("downloader") => return nd_fetch::child::main(),
        Some("hostile") => return downloads::hostile(),
        Some("chain") => service::chain(),
        Some("registry") => registry::main(&args[2]),
        Some("trace") => std::process::exit(trace::main(&args[2..])),
        // For the tests of the packages, on systems of their own.
        Some("releases") => releases::prepare(),
        Some("sign") => releases::sign_file(&args[2], &args[3]),
        Some("serve") => registry::serve_at(&args[2], &args[3..]),
        Some("files") => registry::serve_files(&args[2], &args[3]),
        Some("driver") => driver(&args[2..]),
        // For run-manager-service.sh, which has a system of its own.
        Some("prepare") => {
            system::prepare();
            releases::make();
            system::reset();
        }
        _ => println!("not run: these tests need the container of run-manager.sh"),
    }
    ExitCode::SUCCESS
}

/// What the real program has built in.
fn package() -> Result<Package, String> {
    let text = |name: &str| fs::read_to_string(Path::new(HOME).join(name)).unwrap();
    let times: BTreeMap<String, u64> = serde_json::from_str(&text("times")).unwrap();
    let time = |name: &str| Duration::from_millis(times[name]);
    let programs: BTreeMap<String, Vec<String>> = serde_json::from_str(&text("programs")).unwrap();
    let program = |name: &str| Program {
        path: programs[name][0].as_str().into(),
        args: programs[name][1..].to_vec(),
    };
    Ok(Package {
        // A script that takes the place of nd-manager in a package has the version of that.
        version: std::env::var("TEST_VERSION")
            .unwrap_or_else(|_| text("version"))
            .parse()
            .unwrap(),
        keys: KeyRing::new(&[(&text("fingerprint"), &text("key"))]).unwrap(),
        timing: Timing {
            pause: time("pause"),
            restart: time("restart"),
            ask: time("ask"),
            answer: time("answer"),
            silence: time("silence"),
            loading: time("loading"),
            trial: time("trial"),
            stop: time("stop"),
            look: time("look"),
            lock: time("lock"),
            patience: time("patience"),
            period: time("period"),
            retry: time("retry"),
            first_retry: time("first_retry"),
            longest_first_retry: time("longest_first_retry"),
            spread: time("spread"),
            held: time("held"),
            rest: time("rest"),
            save: time("save"),
        },
        manager: program("manager"),
        downloader: program("downloader"),
    })
}

/// Runs the tests whose names contain one of the words, or all but those that need another container.
fn driver(words: &[String]) {
    system::prepare();
    releases::make();
    let all: Vec<Test> = [
        commands::TESTS,
        service::TESTS,
        downloads::TESTS,
        stuck::TESTS,
        crashes::TESTS,
        migrate::TESTS,
        static_agent::TESTS,
    ]
    .concat();
    let chosen = all.iter().filter(|(name, _)| match words {
        [] => !name.starts_with("special_"),
        words => words.iter().any(|word| name.contains(word.as_str())),
    });
    let mut failed = Vec::new();
    let mut count = 0;
    for (name, test) in chosen {
        count += 1;
        let start = std::time::Instant::now();
        system::reset();
        let passed = std::panic::catch_unwind(test).is_ok();
        println!(
            "{name}: {} ({:.1} s)",
            if passed { "ok" } else { "FAILED" },
            start.elapsed().as_secs_f32()
        );
        if !passed {
            system::show_logs();
            failed.push(name);
        }
    }
    println!("{count} tests, {} failed: {failed:?}", failed.len());
    std::process::exit(i32::from(!failed.is_empty() || count == 0));
}
