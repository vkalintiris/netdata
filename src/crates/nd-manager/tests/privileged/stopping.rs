// SPDX-License-Identifier: GPL-3.0-or-later

//! How long the manager waits when it stops, and what it tells the service manager meanwhile.

use crate::hostile::TRACED_FOR;
use crate::{GRACE, read_line, request, start};
use nd_manager::client::Channel;
use nd_manager::launcher::Launcher;
use nd_manager::service::Service;
use std::os::fd::OwnedFd;
use std::os::unix::net::UnixDatagram;
use std::time::{Duration, Instant};

const AGENT_NEEDS: Duration = GRACE.saturating_mul(4);

/// Stops the manager once the Agent says that it waits.
pub fn driver(mode: &str, mut launcher: Launcher, [stdin, _, stderr]: [OwnedFd; 3]) {
    let address = format!("/tmp/notify-{mode}");
    let socket = UnixDatagram::bind(&address).unwrap();
    let mut service = Service::from_env(|name| match name {
        "NOTIFY_SOCKET" => Some(address.clone().into()),
        "WATCHDOG_USEC" => Some("300000".into()),
        _ => None,
    })
    .unwrap();
    // After the launcher, which blocked the signals that threads must not get.
    let messages = std::thread::spawn(move || {
        let mut messages = Vec::new();
        let mut text = [0; 64];
        while messages.last().is_none_or(|m| m != "END") {
            let n = socket.recv(&mut text).unwrap();
            messages.push(String::from_utf8_lossy(&text[..n]).into_owned());
        }
        messages
    });
    let (mut output, stdout) = std::io::pipe().unwrap();
    let root = launcher
        .start(
            &request("agent", &["agent", mode]),
            [stdin, stdout.into(), stderr],
        )
        .unwrap();
    std::thread::spawn(move || {
        assert_eq!(read_line(&mut output), "waiting");
        unsafe { libc::kill(libc::getpid(), libc::SIGTERM) };
    });
    let began = Instant::now();
    let status = launcher.run(root, &mut service).unwrap();
    let end = UnixDatagram::unbound().unwrap();
    end.send_to(b"END", &address).unwrap();
    let messages = messages.join().unwrap();

    assert_eq!(messages[0], "READY=1");
    let stopping = messages.iter().position(|m| m == "STOPPING=1").unwrap();
    let fed = messages[stopping..].iter().filter(|m| *m == "WATCHDOG=1");
    assert!(fed.count() >= 5, "{messages:?}");
    if mode == "slow" {
        assert_eq!(status, 5 << 8);
        println!("ok   the Agent has no limit to stop, and the watchdog is fed meanwhile");
    } else {
        assert_eq!(status, libc::SIGTERM);
        assert!(began.elapsed() < TRACED_FOR);
        println!("ok   a program that cannot be reaped does not keep the manager from stopping");
    }
}

/// Takes longer to stop than any program may.
pub fn slow_agent() {
    unsafe {
        let mut signals = std::mem::zeroed();
        libc::sigemptyset(&mut signals);
        libc::sigaddset(&mut signals, libc::SIGTERM);
        libc::sigprocmask(libc::SIG_BLOCK, &signals, std::ptr::null_mut());
        println!("waiting");
        libc::sigwait(&signals, &mut 0);
    }
    std::thread::sleep(AGENT_NEEDS);
    std::process::exit(5);
}

pub fn agent_with_traced_program(channel: &Channel) {
    let (_process, mut out) = start(channel, "plain", &["traced"]);
    assert_eq!(read_line(&mut out), "traced");
    println!("waiting");
    std::thread::sleep(Duration::from_secs(600));
}
