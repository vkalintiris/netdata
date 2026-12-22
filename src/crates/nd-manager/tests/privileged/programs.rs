// SPDX-License-Identifier: GPL-3.0-or-later

//! The parts this binary plays when the manager, or a check, starts it.

use crate::{hostile, refused, request, run, start};
use nd_manager::client::{Channel, keep_capabilities_private};
use std::fs::{self, File};
use std::io::{stdin, stdout};
use std::os::fd::FromRawFd;
use std::process::Command;
use std::time::Duration;

pub fn play(part: &str, args: &[String]) {
    match part {
        "status" => print!("{}", own_status()),
        "env" => std::env::vars().for_each(|(k, v)| println!("{k}={v}")),
        "exe" => println!("{} {}", args[0], std::env::current_exe().unwrap().display()),
        "cwd" => println!("{}", std::env::current_dir().unwrap().display()),
        "fds" => list_fds(),
        "cat" => drop(std::io::copy(&mut stdin(), &mut stdout()).unwrap()),
        "copy-extra" => copy_extra(),
        "child-status" => child_status(args[2] == "private"),
        "run" => drop(Command::new(&args[2]).arg("status").status().unwrap()),
        "sleep" => std::thread::sleep(Duration::from_secs(600)),
        "exit" => std::process::exit(args[2].parse().unwrap()),
        "stubborn" => stubborn(),
        "escape" => hostile::escape(),
        "background" => hostile::escape_and_exit(),
        "demoted" => hostile::escape_as_another_user(),
        "files" => println!("{} {}", file_limit().0, file_limit().1),
        "traced" => hostile::be_traced(),
        "nested" => nested(),
        "crowd" => crowd(),
        "tables" => descriptor_tables(&args[2]),
        "signal" => send_signals(&args[2..]),
        "block" => hostile::block_channel(),
        "freeze" => hostile::freeze_new_processes(),
        "trace-me" => hostile::trace_me(),
        "trace" => hostile::trace(args[2].parse().unwrap()),
        // Run by ndsudo as tegrastats.
        "--interval" => {}
        _ => panic!("no such part: {part}"),
    }
}

pub fn own_status() -> String {
    let mut status = fs::read_to_string("/proc/self/status").unwrap();
    // Securebits are not in /proc/self/status; append them so a check can read the marker with the same field helper.
    let bits = unsafe { libc::prctl(libc::PR_GET_SECUREBITS, 0, 0, 0, 0) };
    status.push_str(&format!("Securebits:\t0x{bits:x}\n"));
    status
}

fn file_limit() -> (u64, u64) {
    unsafe {
        let mut limit: libc::rlimit = std::mem::zeroed();
        assert_eq!(libc::getrlimit(libc::RLIMIT_NOFILE, &mut limit), 0);
        (limit.rlim_cur, limit.rlim_max)
    }
}

fn list_fds() {
    let mut fds: Vec<i32> = fs::read_dir("/proc/self/fd")
        .unwrap()
        .map(|e| e.unwrap().file_name().to_str().unwrap().parse().unwrap())
        .collect();
    fds.sort();
    // The directory being read is itself open while it is read.
    println!("{:?}", &fds[..fds.len() - 1]);
}

fn copy_extra() {
    let (mut input, mut output) = unsafe { (File::from_raw_fd(3), File::from_raw_fd(4)) };
    std::io::copy(&mut input, &mut output).unwrap();
}

fn child_status(private: bool) {
    if private {
        keep_capabilities_private().unwrap();
    }
    println!("{}--", own_status());
    Command::new("/proc/self/exe")
        .arg("status")
        .status()
        .unwrap();
}

/// Ignores SIGTERM and leaves a child behind that does too.
fn stubborn() {
    unsafe { libc::signal(libc::SIGTERM, libc::SIG_IGN) };
    let child = unsafe { libc::fork() };
    if child != 0 {
        println!("{child}");
    }
    loop {
        std::thread::sleep(Duration::from_secs(60));
    }
}

/// A plugin that starts a helper through its own channel and may not start anything else.
fn nested() {
    let channel = unsafe { Channel::from_env() }.unwrap().expect("a channel");
    print!("{}", run(&channel, "helper", &["status"]).0);
    println!("{:?}", refused(&channel, request("probe", &["status"])));
}

/// Asks for more helpers than its policy entry allows.
fn crowd() {
    let channel = unsafe { Channel::from_env() }.unwrap().expect("a channel");
    let _running = [0; 2].map(|_| start(&channel, "helper", &["sleep"]));
    println!("{}", refused(&channel, request("helper", &["sleep"])));
}

/// Prints how many threads the manager has, how many of them have `path` open, and how much all have open.
fn descriptor_tables(path: &str) {
    // The descriptors of the request that started this program are closed soon after it runs.
    std::thread::sleep(Duration::from_millis(100));
    let manager = unsafe { libc::getppid() };
    let tasks = fs::read_dir(format!("/proc/{manager}/task")).unwrap();
    let tables: Vec<Vec<String>> = tasks
        .map(|task| {
            let fds = fs::read_dir(task.unwrap().path().join("fd")).unwrap();
            let links = fds.map(|fd| fs::read_link(fd.unwrap().path()).unwrap());
            links.map(|l| l.to_str().unwrap().into()).collect()
        })
        .collect();
    let having = tables.iter().filter(|t| t.iter().any(|l| l == path));
    println!(
        "{} {} {}",
        tables.len(),
        having.count(),
        tables.iter().map(Vec::len).sum::<usize>()
    );
}

/// Sends each signal half a second after the previous one.
fn send_signals(args: &[String]) {
    let pid = args[0].parse().unwrap();
    for signal in &args[1..] {
        std::thread::sleep(Duration::from_millis(500));
        unsafe { libc::kill(pid, signal.parse().unwrap()) };
    }
}
