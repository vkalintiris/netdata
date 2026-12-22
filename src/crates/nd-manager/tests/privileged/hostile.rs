// SPDX-License-Identifier: GPL-3.0-or-later

//! What a compromised process of the Netdata account can try against the manager, and the checks that it fails.

use crate::{GRACE, null, read_line, request, run, start};
use nd_manager::client::Channel;
use nd_manager::proto::Status;
use std::fs::{self, File};
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::os::fd::{AsFd, AsRawFd, BorrowedFd};
use std::os::unix::fs::symlink;
use std::os::unix::net::UnixStream;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const SOON: Duration = Duration::from_secs(2);

/// Hands over a status socket that is already full, and keeps making it a blocking one.
pub fn unread_status(channel: &Channel) {
    let (_unread, mut status) = UnixStream::pair().unwrap();
    status.set_nonblocking(true).unwrap();
    while status.write(b"x").is_ok() {}
    let null = null();
    let exit = serde_json::to_vec(&request("plain", &["exit", "0"])).unwrap();
    channel
        .send_with_fds(
            &exit,
            &[null.as_fd(), null.as_fd(), null.as_fd(), status.as_fd()],
        )
        .unwrap();
    let began = Instant::now();
    while began.elapsed() < Duration::from_millis(100) {
        status.set_nonblocking(false).unwrap();
    }
    assert_eq!(run(channel, "plain", &["exit", "0"]).1, 0);
    assert!(began.elapsed() < SOON);
}

/// A program makes the manager close a socket that takes a minute to close, then the Agent goes on as if nothing
/// happened.
pub fn blocked_channel(channel: &Channel) {
    let (mut process, mut out) = start(channel, "hostile", &["block"]);
    assert_eq!(read_line(&mut out), "blocked");
    let began = Instant::now();
    assert_eq!(run(channel, "plain", &["exit", "0"]).1, 0);
    assert!(began.elapsed() < SOON, "{:?}", began.elapsed());

    // Only the thread that serves the program holds what it sent.
    let (tables, _) = run(channel, "inspector", &["tables", "/etc/group"]);
    let counts: Vec<usize> = tables
        .split_whitespace()
        .map(|n| n.parse().unwrap())
        .collect();
    assert!(counts[0] >= 3 && counts[1] == 1, "{tables}");

    process.stop().unwrap();
    assert_eq!(
        process.next_status().unwrap(),
        Some(Status::Exited {
            wait_status: libc::SIGTERM
        })
    );
    // Its own program has the same pipe, and must be stopped although that thread is still blocked.
    out.read_to_end(&mut Vec::new()).unwrap();
    assert!(began.elapsed() < SOON);
}

pub fn block_channel() {
    let channel = unsafe { Channel::from_env() }.unwrap().expect("a channel");
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    // This program keeps the listener open after the present one is gone.
    let null = null();
    let mut child = channel
        .start(
            &request("plain", &["sleep"]),
            [listener.as_fd(), std::io::stdout().as_fd(), null.as_fd()],
            &[],
        )
        .unwrap();
    assert!(matches!(
        child.next_status().unwrap(),
        Some(Status::Started { .. })
    ));

    // Only the last one to close a socket waits for it. If that is this program, it lost the race: try again.
    let began = loop {
        let began = Instant::now();
        send_and_close(&channel, lingering(&listener, 1));
        if began.elapsed() < Duration::from_millis(500) {
            break began;
        }
    };
    // The channel is blocked for the rest of the second, long enough to win the race with the real one.
    send_and_close(&channel, lingering(&listener, 60));
    std::thread::sleep(Duration::from_millis(1500).saturating_sub(began.elapsed()));
    println!("blocked");
    std::thread::sleep(Duration::from_secs(600));
}

/// A socket whose last close takes `seconds`, because it has data nobody reads.
fn lingering(listener: &TcpListener, seconds: i32) -> TcpStream {
    let mut stream = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
    let linger = libc::linger {
        l_onoff: 1,
        l_linger: seconds,
    };
    let ret = unsafe {
        libc::setsockopt(
            stream.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_LINGER,
            (&raw const linger).cast(),
            size_of_val(&linger) as _,
        )
    };
    assert_eq!(ret, 0);
    stream.set_nonblocking(true).unwrap();
    while stream.write(&[0; 65536]).is_ok() {}
    stream
}

fn send_and_close(channel: &Channel, lingering: TcpStream) {
    let null = null();
    let (_answer, status) = UnixStream::pair().unwrap();
    let group = File::open("/etc/group").unwrap();
    channel
        .send_with_fds(
            b"{",
            &[
                lingering.as_fd(),
                null.as_fd(),
                null.as_fd(),
                status.as_fd(),
                group.as_fd(),
            ],
        )
        .unwrap();
}

/// Another process of the same user stops programs as soon as they exist, some of them before exec.
pub fn frozen_start(channel: &Channel) {
    let (freezer, mut out) = start(channel, "plain", &["freeze"]);
    read_line(&mut out);
    let began = Instant::now();
    let (mut before_exec, mut starts) = (0, 0);
    while before_exec < 3 && began.elapsed() < Duration::from_secs(6) {
        starts += 1;
        let null = null();
        let mut process = channel
            .start(&request("plain", &["exit", "0"]), [null.as_fd(); 3], &[])
            .unwrap();
        if !readable(process.as_fd(), GRACE) {
            before_exec += 1;
        }
        // Everything ends, frozen or not.
        process.stop().unwrap();
        while process.next_status().unwrap().is_some() {}
    }
    println!("     {before_exec} of {starts} programs were frozen before exec");
    drop(freezer);
    out.read_to_end(&mut Vec::new()).unwrap();
    assert_eq!(run(channel, "plain", &["exit", "0"]).1, 0);
}

fn readable(fd: BorrowedFd, limit: Duration) -> bool {
    let mut poll = libc::pollfd {
        fd: fd.as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    };
    unsafe { libc::poll(&mut poll, 1, limit.as_millis() as i32) > 0 }
}

pub fn freeze_new_processes() {
    println!("freezing");
    let own = std::process::id() as i32;
    loop {
        let load = fs::read_to_string("/proc/loadavg").unwrap();
        let last: i32 = load.split_whitespace().last().unwrap().parse().unwrap();
        for pid in (last..last + 4).filter(|pid| *pid > own) {
            unsafe { libc::kill(pid, libc::SIGSTOP) };
        }
    }
}

/// The path leads through a directory of the Netdata account, which replaces the link all the time.
pub fn swapped_link(channel: &Channel) {
    let (swapper, mut out) = start(channel, "plain", &["swap"]);
    read_line(&mut out);
    let mut ran = 0;
    for _ in 0..300 {
        let (reader, writer) = std::io::pipe().unwrap();
        let null = null();
        let mut process = channel
            .start(
                &request("linked", &["exe"]),
                [null.as_fd(), writer.as_fd(), null.as_fd()],
                &[],
            )
            .unwrap();
        drop(writer);
        if let Some(Status::Started { .. }) = process.next_status().unwrap() {
            let out = std::io::read_to_string(reader).unwrap();
            assert_eq!(out, "/opt/t/privileged /opt/t/privileged\n");
            ran += 1;
        }
    }
    assert!(ran > 0);
    drop(swapper);
}

pub fn swap_link() {
    println!("swapping");
    loop {
        for target in ["/opt/writable/program", "/opt/t/privileged"] {
            symlink(target, "/opt/links/new").unwrap();
            fs::rename("/opt/links/new", "/opt/links/linked").unwrap();
        }
    }
}

/// Lets another process trace this one. The kernel then reports this one's death to the tracer, not to the manager.
pub fn be_traced() {
    unsafe { libc::prctl(libc::PR_SET_PTRACER, libc::PR_SET_PTRACER_ANY, 0, 0, 0) };
    let mut tracer = Command::new("/proc/self/exe")
        .args(["trace", &std::process::id().to_string()])
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    assert_eq!(read_line(tracer.stdout.as_mut().unwrap()), "tracing");
}

pub fn trace(pid: libc::pid_t) {
    unsafe {
        // Out of reach of the signals sent to the group of the traced process.
        assert!(libc::setsid() > 0);
        assert_eq!(libc::ptrace(libc::PTRACE_SEIZE, pid, 0, 0), 0);
    }
    println!("tracing");
    std::thread::sleep(Duration::from_secs(15));
}
