// SPDX-License-Identifier: GPL-3.0-or-later

//! What a compromised process of the Netdata account can try against the manager, and the checks that it fails.

use crate::{GRACE, UID, caps, field, null, read_line, refused, request, run, start};
use nd_manager::client::Channel;
use nd_manager::proto::Status;
use std::ffi::CStr;
use std::fs::{self, File};
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::os::fd::{AsFd, AsRawFd, BorrowedFd};
use std::os::unix::net::UnixStream;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const SOON: Duration = Duration::from_secs(2);
/// Longer than the manager waits for a program that it killed.
pub const TRACED_FOR: Duration = Duration::from_secs(20);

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

/// What a program leaves behind in another session keeps its privileges, and must not outlive it.
pub fn escaped_child(channel: &Channel) {
    leaves_nothing(channel, "private");
}

/// It has uid 0 without no_new_privs, as what a setuid file started would.
pub fn escaped_child_of_setuid_entry(channel: &Channel) {
    leaves_nothing(channel, "owner");
}

fn leaves_nothing(channel: &Channel, program: &str) {
    let (process, mut out) = start(channel, program, &["escape"]);
    let pid = read_line(&mut out);
    process.stop().unwrap();
    // The pipe closes only when both are gone.
    let began = Instant::now();
    assert!(readable(out.as_fd(), SOON), "{pid} is alive");
    assert_eq!(out.read(&mut [0]).unwrap(), 0);
    assert!(began.elapsed() < SOON);
}

/// As a mail program does to deliver in the background.
pub fn escaped_children_of_files(channel: &Channel) {
    let cases = [
        ("/opt/t/setuid", "background", "7001 0 0 0"),
        ("/opt/t/setuid", "demoted", "1 1 1 1"),
        ("/opt/t/filecaps", "background", "7001 7001 7001 7001"),
    ];
    let left = cases.map(|(program, part, _)| {
        let output = Command::new(program).arg(part).output().unwrap();
        String::from_utf8(output.stdout).unwrap().trim().to_string()
    });
    // The exit of any program makes the manager look for orphans.
    for _ in 0..3 {
        run(channel, "plain", &["exit", "0"]);
    }
    std::thread::sleep(Duration::from_millis(100));
    for ((program, part, uid), pid) in cases.iter().zip(left) {
        let status = fs::read_to_string(format!("/proc/{pid}/status"));
        let status = status.unwrap_or_else(|_| panic!("{program} {part} was killed"));
        assert_eq!(field(&status, "Uid"), *uid);
        assert_ne!(caps(&status, "CapPrm"), 0);
        assert_ne!(field(&status, "PPid"), std::process::id().to_string());
        // The one of another user cannot be killed from here, and ends by itself.
        unsafe { libc::kill(pid.parse().unwrap(), libc::SIGKILL) };
    }
}

/// Leaves a grandchild in a session of its own and prints its pid.
pub fn escape() {
    leave_grandchild();
    std::thread::sleep(Duration::from_secs(600));
}

/// The grandchild closes the output, for a caller that waits until everything was printed.
pub fn escape_and_exit() {
    if leave_grandchild() {
        unsafe { (0..3).for_each(|fd| _ = libc::close(fd)) };
        std::thread::sleep(Duration::from_secs(20));
    }
}

/// As a daemon that a setuid program starts for another user, with one capability left.
pub fn escape_as_another_user() {
    let net_raw = 1u32 << 13;
    let header = [0x2008_0522u32, 0];
    let sets = [net_raw, net_raw, 0, 0, 0, 0];
    unsafe {
        assert_eq!(libc::prctl(libc::PR_SET_KEEPCAPS, 1, 0, 0, 0), 0);
        assert_eq!(libc::setresuid(1, 1, 1), 0);
        let set = libc::syscall(libc::SYS_capset, header.as_ptr(), sets.as_ptr());
        assert_eq!(set, 0);
    }
    escape_and_exit();
}

/// Returns whether this is the grandchild.
fn leave_grandchild() -> bool {
    unsafe {
        let child = libc::fork();
        if child != 0 {
            libc::waitpid(child, std::ptr::null_mut(), 0);
            return false;
        }
        assert!(libc::setsid() > 0);
        if libc::fork() != 0 {
            libc::_exit(0);
        }
        libc::signal(libc::SIGTERM, libc::SIG_IGN);
        println!("{}", libc::getpid());
    }
    true
}

/// Gives a file CAP_NET_RAW, permitted and effective, as setcap(8) does.
pub fn set_net_raw(file: &str) {
    let (version_2, effective, net_raw) = (0x0200_0000u32, 1, 1 << 13);
    let value: Vec<u8> = [version_2 | effective, net_raw, 0, 0, 0]
        .iter()
        .flat_map(|word| word.to_le_bytes())
        .collect();
    set_attribute(file, c"security.capability", &value);
}

/// Someone else's directory is on the way to the program, though the program itself is root's.
pub fn links_of_others(channel: &Channel) {
    for name in ["linked", "granted"] {
        let reason = refused(channel, request(name, &["exe"]));
        assert!(reason.contains("other than root"), "{name}: {reason}");
    }
    let (out, _) = run(channel, "rootlink", &["exe"]);
    assert_eq!(out, "/opt/t/privileged /opt/t/privileged\n");
}

/// Gives the Netdata account write access to a directory of root's with an access list (acl(5)).
pub fn grant(dir: &str) {
    let mut list = 2u32.to_le_bytes().to_vec();
    let anyone = u32::MAX;
    for (tag, access, id) in [
        (1u16, 7u16, anyone),
        (2, 7, UID),
        (4, 5, anyone),
        (0x10, 7, anyone),
        (0x20, 5, anyone),
    ] {
        list.extend(tag.to_le_bytes());
        list.extend(access.to_le_bytes());
        list.extend(id.to_le_bytes());
    }
    set_attribute(dir, c"system.posix_acl_access", &list);
}

fn set_attribute(file: &str, name: &CStr, value: &[u8]) {
    let path = std::ffi::CString::new(file).unwrap();
    let set = unsafe {
        libc::setxattr(
            path.as_ptr(),
            name.as_ptr(),
            value.as_ptr().cast(),
            value.len(),
            0,
        )
    };
    let error = std::io::Error::last_os_error();
    assert_eq!(set, 0, "{file}: {error}");
}

/// Has another process trace this one, and sleeps. The kernel reports the death of this one to the tracer, not to the
/// manager.
pub fn be_traced() {
    unsafe { libc::prctl(libc::PR_SET_PTRACER, libc::PR_SET_PTRACER_ANY, 0, 0, 0) };
    let mut tracer = Command::new("/proc/self/exe")
        .args(["trace", &std::process::id().to_string()])
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    assert_eq!(read_line(tracer.stdout.as_mut().unwrap()), "tracing");
    println!("traced");
    std::thread::sleep(Duration::from_secs(600));
}

/// A program that makes the manager its tracer and stops neither passes for one that ended, nor hides others.
pub fn tracing_manager(channel: &Channel) {
    for _ in 0..3 {
        let (mut process, mut out) = start(channel, "plain", &["trace-me"]);
        assert_eq!(read_line(&mut out), "stopping");
        assert_eq!(run(channel, "plain", &["exit", "3"]).1, 3 << 8);
        assert_eq!(
            process.next_status().unwrap(),
            Some(Status::Exited {
                wait_status: libc::SIGKILL
            })
        );
    }
}

/// Makes the manager the tracer of this process, and stops.
pub fn trace_me() {
    println!("stopping");
    unsafe {
        assert_eq!(libc::ptrace(libc::PTRACE_TRACEME, 0, 0, 0), 0);
        libc::raise(libc::SIGSTOP);
    }
    std::thread::sleep(Duration::from_secs(600));
}

pub fn trace(pid: libc::pid_t) {
    unsafe {
        // Out of reach of the signals sent to the group of the traced process.
        assert!(libc::setsid() > 0);
        assert_eq!(libc::ptrace(libc::PTRACE_SEIZE, pid, 0, 0), 0);
    }
    println!("tracing");
    std::thread::sleep(TRACED_FOR);
}
