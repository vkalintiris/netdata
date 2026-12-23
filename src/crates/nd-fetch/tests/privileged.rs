// SPDX-License-Identifier: GPL-3.0-or-later

//! The pair as it is meant to run: the parent as root, the child as somebody else. See run-privileged.sh.

mod common;

use common::*;
use nd_fetch::*;
use rustix::fs::{FallocateFlags, fallocate};
use rustix::net::sockopt::set_socket_linger;
use rustix::net::{
    RecvAncillaryBuffer, RecvAncillaryMessage, RecvFlags, SendAncillaryBuffer,
    SendAncillaryMessage, SendFlags, recvmsg, sendmsg,
};
use rustix::process::{Pid, Signal, kill_process};
use std::collections::BTreeMap;
use std::convert::Infallible;
use std::ffi::OsString;
use std::fs::{self, File, Permissions};
use std::io::{IoSlice, IoSliceMut, Read, Write};
use std::mem::MaybeUninit;
use std::net::{TcpListener, TcpStream};
use std::ops::ControlFlow;
use std::os::fd::{AsFd, AsRawFd, BorrowedFd};
use std::os::unix::fs::{FileExt, MetadataExt, PermissionsExt, chown};
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::LazyLock;
use std::time::{Duration, Instant};

const PROGRAM: &str = env!("CARGO_BIN_EXE_nd-fetch");
const NOBODY: u32 = 65534;
/// Only root can write here, and nobody else can even look.
const STAGING: &str = "/work/staging";
const SECRET: &str = "/work/secret";

static RELEASE: LazyLock<Release> = LazyLock::new(|| Release::new([3_000_000, 200_000]));

fn main() {
    let args: Vec<_> = std::env::args().skip(1).collect();
    match args.first().map(|a| &a[..]) {
        Some("hostile") => return hostile(&args[1]),
        Some("spy") => return spy(&args[1]),
        Some("dying-parent") => return dying_parent(args[1].parse().unwrap()),
        _ => {}
    }
    if !rustix::process::geteuid().is_root() || !Path::new("/.dockerenv").exists() {
        println!("not run: use tests/run-privileged.sh");
        return;
    }
    fs::create_dir(STAGING).unwrap();
    fs::set_permissions(STAGING, Permissions::from_mode(0o700)).unwrap();
    fs::write(SECRET, "secret").unwrap();
    fs::set_permissions(SECRET, Permissions::from_mode(0o600)).unwrap();
    let tests: &[(&str, fn())] = &[
        (
            "a_release_and_what_its_downloader_could_do",
            a_release_and_what_its_downloader_could_do,
        ),
        (
            "a_downloader_cannot_reach_anything",
            a_downloader_cannot_reach_anything,
        ),
        (
            "a_downloader_cannot_write_more",
            a_downloader_cannot_write_more,
        ),
        (
            "a_downloader_cannot_reserve_the_disk",
            a_downloader_cannot_reserve_the_disk,
        ),
        (
            "a_downloader_that_takes_data_away",
            a_downloader_that_takes_data_away,
        ),
        (
            "a_downloader_that_makes_its_parent_wait",
            a_downloader_that_makes_its_parent_wait,
        ),
        ("a_downloader_that_is_traced", a_downloader_that_is_traced),
        ("a_full_disk", a_full_disk),
        ("not_as_root", not_as_root),
        (
            "the_credentials_of_somebody_else",
            the_credentials_of_somebody_else,
        ),
        ("it_dies_with_its_parent", it_dies_with_its_parent),
    ];
    for (name, test) in tests {
        test();
        println!("{name} ... ok");
    }
}

fn staged(name: &str) -> File {
    let mut options = File::options();
    let path = Path::new(STAGING).join(name);
    options
        .read(true)
        .write(true)
        .create(true)
        .open(path)
        .unwrap()
}

fn archive(file: &File) -> Archive<'_> {
    let artifact = &RELEASE.archives[0];
    Archive {
        digest: artifact.digest,
        size: artifact.size,
        file,
    }
}

fn quiet(_: Event) -> ControlFlow<()> {
    ControlFlow::Continue(())
}

/// The downloaders that run now.
fn downloaders() -> Vec<PathBuf> {
    let entries = fs::read_dir("/proc").unwrap().flatten();
    entries
        .map(|entry| entry.path())
        .filter(|path| fs::read_to_string(path.join("comm")).is_ok_and(|name| name == "nd-fetch\n"))
        .collect()
}

fn a_release_and_what_its_downloader_could_do() {
    let slow = |request: &Request| Reply {
        trickle: Some((100_000, Duration::from_millis(40))),
        ..RELEASE.answer(request)
    };
    let server = Server::new(slow);
    let temp = Path::new("/work");
    let config = Config {
        credentials_file: Some(credentials(temp, &[&server.host()])),
        ..config(vec![server.source()])
    };
    let downloader = downloader(&config);
    let found = downloader.document(&TAG.parse().unwrap(), Ok::<_, Infallible>, &mut quiet);
    assert_eq!(found.unwrap().value, RELEASE.signed);

    // Something that a careless parent has left open.
    let careless = File::open(SECRET).unwrap();
    rustix::io::fcntl_setfd(&careless, rustix::io::FdFlags::empty()).unwrap();

    let file = staged("release");
    let mut looked = false;
    let result = downloader.archives(&[archive(&file)], 0, &mut |event| {
        let Event::Progress { done, .. } = event else {
            panic!("{event:?}")
        };
        if done > 0 && !looked {
            look_at(&downloaders()[0]);
            looked = true;
        }
        ControlFlow::Continue(())
    });
    result.unwrap();
    assert!(looked && content(&file) == RELEASE.archive(0));
    let metadata = file.metadata().unwrap();
    assert_eq!((metadata.uid(), metadata.mode() & 0o777), (0, 0o644));
    assert!(downloaders().is_empty());
}

fn look_at(process: &Path) {
    let status = fs::read_to_string(process.join("status")).unwrap();
    let status: BTreeMap<_, _> = status
        .lines()
        .filter_map(|line| line.split_once(':'))
        .map(|(name, value)| (name, value.trim()))
        .collect();
    let nobody = vec![NOBODY.to_string(); 4].join("\t");
    assert_eq!((status["Uid"], status["Gid"]), (&nobody[..], &nobody[..]));
    assert_eq!(status["Groups"], "");
    for set in ["CapInh", "CapPrm", "CapEff", "CapBnd", "CapAmb"] {
        assert_eq!(status[set], "0000000000000000", "{set}");
    }
    assert_eq!(status["NoNewPrivs"], "1");
    // Linux tells this since 5.9. The container has filters of its own.
    if let Some(filters) = status.get("Seccomp_filters") {
        let own = fs::read_to_string("/proc/self/status").unwrap();
        let own = own.lines().find_map(|l| l.strip_prefix("Seccomp_filters:"));
        let own: u32 = own.unwrap().trim().parse().unwrap();
        assert_eq!(filters.parse::<u32>().unwrap(), own + 1);
    }

    let limits = fs::read_to_string(process.join("limits")).unwrap();
    let limit = |name: &str| {
        let line = limits.lines().find(|line| line.starts_with(name)).unwrap();
        let mut values = line[name.len()..].split_whitespace();
        let (soft, hard) = (values.next().unwrap(), values.next().unwrap());
        assert_eq!(soft, hard, "{name}");
        soft.parse::<u64>().unwrap()
    };
    assert_eq!(limit("Max file size"), RELEASE.archives[0].size);
    assert_eq!(limit("Max core file size"), 0);
    assert_eq!(limit("Max open files"), 33);
    assert_eq!(limit("Max address space"), 512 << 20);

    assert_eq!(fs::read(process.join("environ")).unwrap(), b"");
    assert_eq!(
        fs::read(process.join("cmdline")).unwrap(),
        [PROGRAM.as_bytes(), b"\0"].concat()
    );
    assert_eq!(fs::read_link(process.join("cwd")).unwrap(), Path::new("/"));
    let stat = fs::read_to_string(process.join("stat")).unwrap();
    let session = stat.split(' ').nth(5).unwrap();
    assert_eq!(session, process.file_name().unwrap().to_str().unwrap());

    // The connection and what TLS needs, but no file of ours except the archive.
    let open: Vec<_> = fs::read_dir(process.join("fd"))
        .unwrap()
        .map(|entry| fs::read_link(entry.unwrap().path()).unwrap())
        .map(|link| link.to_str().unwrap().to_owned())
        .filter(|link| {
            !["socket:", "pipe:"]
                .iter()
                .any(|kind| link.starts_with(kind))
        })
        .collect();
    let allowed = ["/dev/null", "/dev/urandom", "/work/staging/release"];
    assert!(
        open.iter().all(|link| allowed.contains(&&link[..])),
        "{open:?}"
    );
    assert!(open.iter().any(|link| link == allowed[2]), "{open:?}");

    // Another process of the same user cannot take the credentials out of it.
    let spy = Command::new(std::env::current_exe().unwrap())
        .args([OsString::from("spy"), process.into()])
        .uid(NOBODY)
        .gid(NOBODY)
        .output()
        .unwrap();
    assert!(
        spy.status.success(),
        "{}",
        String::from_utf8_lossy(&spy.stderr)
    );
}

fn spy(process: &str) {
    for name in ["mem", "environ", "maps"] {
        let path = Path::new(process).join(name);
        let read = File::open(path).and_then(|mut file| file.read(&mut [0; 16]));
        assert!(read.is_err(), "{name}");
    }
    assert!(fs::read_dir(Path::new(process).join("fd")).is_err());
}

/// Runs this program as the child, which then does something bad.
fn hostile_downloader(what: &str) -> Downloader {
    Downloader {
        program: std::env::current_exe().unwrap(),
        args: vec!["hostile".into(), what.into()],
        ..downloader(&Config {
            total_timeout: 10,
            ..config(vec![nowhere()])
        })
    }
}

fn nowhere() -> Source {
    Source {
        repository: "127.0.0.1:1/a".parse().unwrap(),
        plain_http: true,
        token_service: None,
    }
}

/// How the child ended.
fn reason(result: Result<(), Error>) -> Reason {
    match result {
        Err(Error::Sources(mut failures)) => failures.remove(0).reason,
        other => panic!("{other:?}"),
    }
}

fn hostile(what: &str) {
    let mut stdout = std::io::stdout();
    let mut report = |report: &str| {
        stdout.write_all(&[0]).unwrap();
        stdout
            .write_all(&(report.len() as u32).to_le_bytes())
            .unwrap();
        stdout.write_all(report.as_bytes()).unwrap();
        stdout.flush().unwrap();
    };
    report(r#""ready""#);
    let mut space = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(1))];
    let mut control = RecvAncillaryBuffer::new(&mut space);
    let mut byte = [0];
    let (stdin, flags) = (std::io::stdin(), RecvFlags::empty());
    recvmsg(
        stdin.as_fd(),
        &mut [IoSliceMut::new(&mut byte)],
        &mut control,
        flags,
    )
    .unwrap();
    let file = control.drain().find_map(|message| match message {
        RecvAncillaryMessage::ScmRights(mut files) => files.next().map(File::from),
        _ => None,
    });
    let file = file.unwrap();
    let size = RELEASE.archives[0].size;
    // Some need a number too.
    let (what, port) = what.split_once(':').unwrap_or((what, "0"));
    match what {
        "write" => {
            let _ = file.write_all_at(&vec![7; size as usize + 1], 0);
            let _ = file.write_all_at(b"x", size);
        }
        "reserve" => {
            // The file keeps its size, so the limit does not apply.
            fallocate(&file, FallocateFlags::KEEP_SIZE, 0, 1 << 30).unwrap();
            // Longer than it takes to notice.
            std::thread::sleep(Duration::from_secs(1));
        }
        "shrink" => {
            file.set_len(size).unwrap();
            file.set_len(5).unwrap();
        }
        "linger" => {
            let sent = send_lingering(stdin.as_fd(), port.parse().unwrap());
            file.write_all_at(&[b'0' + u8::from(sent)], 0).unwrap();
            file.set_len(size).unwrap();
        }
        "traced-by-parent" | "traced-by-another" => {
            if what == "traced-by-parent" {
                assert_eq!(unsafe { libc::ptrace(libc::PTRACE_TRACEME, 0, 0, 0) }, 0);
            } else {
                be_traced();
            }
            file.set_len(size).unwrap();
            // A thread that writes until the process is gone. The stop of the first one leaves it alone if only that is
            // traced.
            std::thread::spawn(move || {
                for n in 1..=u64::MAX {
                    let _ = file.write_all_at(&n.to_le_bytes(), 0);
                    std::thread::sleep(Duration::from_millis(5));
                }
            });
            std::thread::sleep(Duration::from_millis(50));
            if what == "traced-by-parent" {
                unsafe {
                    let thread = libc::syscall(libc::SYS_gettid);
                    libc::syscall(libc::SYS_tkill, thread, libc::SIGSTOP);
                }
                std::thread::sleep(Duration::from_secs(60));
            }
        }
        "reach" => {
            let done = reach(&file).join(", ");
            file.write_all_at(done.as_bytes(), 0).unwrap();
            file.set_len(size).unwrap();
        }
        _ => unreachable!(),
    }
    report(r#""done""#);
    std::thread::sleep(Duration::from_secs(9));
}

/// Sends its parent a socket whose last close takes 8 seconds, because it has data nobody reads.
fn send_lingering(parent: BorrowedFd, port: u16) -> bool {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
    set_socket_linger(&stream, Some(Duration::from_secs(8))).unwrap();
    stream.set_nonblocking(true).unwrap();
    while stream.write(&[0; 65536]).is_ok() {}
    let files = [stream.as_fd()];
    let mut space = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(1))];
    let mut control = SendAncillaryBuffer::new(&mut space);
    control.push(SendAncillaryMessage::ScmRights(&files));
    let data = [IoSlice::new(b"x")];
    let sent = sendmsg(parent, &data, &mut control, SendFlags::NOSIGNAL).is_ok();
    if !sent {
        // Closing it would block this process.
        std::mem::forget(stream);
    }
    sent
}

/// Lets a process of the same user trace this one. The kernel then tells that one of the end of this one first.
fn be_traced() {
    unsafe {
        libc::prctl(libc::PR_SET_DUMPABLE, 1);
        libc::prctl(libc::PR_SET_PTRACER, libc::PR_SET_PTRACER_ANY);
        let mut ready = [0; 2];
        assert_eq!(libc::pipe(ready.as_mut_ptr()), 0);
        let own = libc::getpid();
        if libc::fork() == 0 {
            libc::setsid();
            // Only the tracing may be what the parent waits for.
            libc::close(0);
            libc::close(1);
            let result = [libc::ptrace(libc::PTRACE_SEIZE, own, 0, 0) as u8];
            libc::write(ready[1], result.as_ptr().cast(), 1);
            libc::sleep(20);
            libc::_exit(0);
        }
        let mut result = [1u8];
        libc::read(ready[0], result.as_mut_ptr().cast(), 1);
        assert_eq!(result, [0]);
    }
}

/// What the child could do that it should not.
fn reach(file: &File) -> Vec<&'static str> {
    let me = std::env::current_exe().unwrap();
    let staged = format!("/proc/self/fd/{}/../other", file.as_raw_fd());
    let parent = rustix::process::getppid().unwrap();
    let limit = rustix::process::Rlimit {
        current: None,
        maximum: None,
    };
    // A program that belongs to root and has the bit that gives its user.
    let status = Command::new("/work/setuid").args(["-u"]).output();
    let user = status.map(|output| String::from_utf8_lossy(&output.stdout).trim().to_owned());
    let attempts = [
        ("read a secret", fs::read(SECRET).is_ok()),
        ("list the directory", fs::read_dir(STAGING).is_ok()),
        (
            "create a file there",
            File::create(Path::new(STAGING).join("other")).is_ok(),
        ),
        (
            "create a file through the open one",
            File::create(staged).is_ok(),
        ),
        ("create a file elsewhere", File::create("/other").is_ok()),
        ("replace the program", fs::write(me, "x").is_ok()),
        (
            "change the owner",
            chown(
                format!("/proc/self/fd/{}", file.as_raw_fd()),
                Some(NOBODY),
                None,
            )
            .is_ok(),
        ),
        (
            "kill the parent",
            kill_process(parent, Signal::CONT).is_ok(),
        ),
        (
            "read the parent",
            fs::read(format!("/proc/{}/environ", parent.as_raw_nonzero())).is_ok(),
        ),
        (
            "raise the limit",
            rustix::process::setrlimit(rustix::process::Resource::Fsize, limit).is_ok(),
        ),
        (
            "be root",
            rustix::thread::set_thread_uid(rustix::process::Uid::ROOT).is_ok(),
        ),
        ("become root by exec", user.unwrap() != NOBODY.to_string()),
    ];
    attempts
        .into_iter()
        .filter(|(_, done)| *done)
        .map(|(name, _)| name)
        .collect()
}

fn a_downloader_cannot_reach_anything() {
    fs::copy("/usr/bin/id", "/work/setuid").unwrap();
    fs::set_permissions("/work/setuid", Permissions::from_mode(0o4755)).unwrap();
    // The bit does work for others.
    let output = Command::new("/work/setuid")
        .arg("-u")
        .uid(NOBODY)
        .gid(NOBODY)
        .output()
        .unwrap();
    assert_eq!(output.stdout, b"0\n");
    let file = staged("reach");
    let result = hostile_downloader("reach").archives(&[archive(&file)], 0, &mut quiet);
    result.unwrap();
    let done = content(&file);
    let done = String::from_utf8_lossy(&done);
    assert_eq!(done.trim_end_matches('\0'), "");
}

fn a_downloader_cannot_write_more() {
    let file = staged("write");
    let result = hostile_downloader("write").archives(&[archive(&file)], 0, &mut quiet);
    let Reason::Downloader(Some(status)) = reason(result) else {
        panic!()
    };
    assert_eq!(status.signal(), Some(Signal::XFSZ.as_raw()));
    assert_eq!(content(&file).len() as u64, RELEASE.archives[0].size);
}

fn a_downloader_cannot_reserve_the_disk() {
    // Not in the tmpfs, which does apply the limit.
    let mut options = File::options();
    let file = options
        .read(true)
        .write(true)
        .create(true)
        .open("/reserve")
        .unwrap();
    let space = || file.metadata().unwrap().blocks() * 512;
    let mut most = 0;
    let result = hostile_downloader("reserve").archives(&[archive(&file)], 0, &mut |_| {
        most = most.max(space());
        ControlFlow::Continue(())
    });
    match reason(result) {
        Reason::Downloader(None) => assert!(most >= 1 << 30),
        // The file system of this host does not support it.
        Reason::Downloader(Some(status)) => println!("  not tried: {status}"),
        other => panic!("{other:?}"),
    }
    // It does not stay in the way of the next attempt.
    assert_eq!(space(), 0);
    fs::remove_file("/reserve").unwrap();
}

fn a_downloader_that_takes_data_away() {
    let file = staged("shrink");
    let result = hostile_downloader("shrink").archives(&[archive(&file)], 0, &mut quiet);
    assert!(matches!(reason(result), Reason::Downloader(None)));
}

fn a_downloader_that_makes_its_parent_wait() {
    let file = staged("linger");
    // It outlives the child, or the connection would end with that.
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let what = format!("linger:{}", listener.local_addr().unwrap().port());
    let begin = Instant::now();
    let result = hostile_downloader(&what).archives(&[archive(&file)], 0, &mut quiet);
    assert!(result.is_ok(), "{result:?}");
    assert!(
        begin.elapsed() < Duration::from_secs(6),
        "{:?}",
        begin.elapsed()
    );
    let mut sent = [0];
    file.read_exact_at(&mut sent, 0).unwrap();
    assert_eq!(&sent, b"0");
}

/// However it is traced, it is dead when its parent goes on.
fn a_downloader_that_is_traced() {
    for what in ["traced-by-parent", "traced-by-another"] {
        let file = staged(what);
        let begin = Instant::now();
        let downloader = Downloader {
            program: std::env::current_exe().unwrap(),
            args: vec!["hostile".into(), what.into()],
            ..downloader(&Config {
                total_timeout: 3,
                ..config(vec![nowhere()])
            })
        };
        let result = downloader.archives(&[archive(&file)], 0, &mut quiet);
        let took = begin.elapsed();
        // The one that is stopped says nothing more.
        let stopped = what == "traced-by-parent";
        assert_eq!(
            matches!(result, Err(Error::Timeout(_))),
            stopped,
            "{what}: {result:?}"
        );
        assert!(stopped || result.is_ok(), "{what}: {result:?}");
        assert!(took < Duration::from_secs(8), "{what}: {took:?}");
        let content = || {
            let mut content = [0; 8];
            file.read_exact_at(&mut content, 0).unwrap();
            u64::from_le_bytes(content)
        };
        let before = content();
        assert_ne!(before, 0, "{what}: it never wrote");
        std::thread::sleep(Duration::from_millis(300));
        assert_eq!(content(), before, "{what}: it still writes");
    }
}

fn a_full_disk() {
    let server = Server::new(|request| RELEASE.answer(request));
    let mut options = File::options();
    let file = options
        .read(true)
        .write(true)
        .create(true)
        .open("/small/file")
        .unwrap();
    let downloader = downloader(&config(vec![server.source(), server.source()]));
    let error = downloader
        .archives(&[archive(&file)], 0, &mut quiet)
        .unwrap_err();
    assert!(
        matches!(&error, Error::File(e) if e.kind() == std::io::ErrorKind::StorageFull),
        "{error:?}"
    );
    // No other source is asked, and the rest can follow when there is space.
    assert_eq!(server.log().len(), 1);
    let have = file.metadata().unwrap().len();
    assert!(have > 0);
    let larger = staged("larger");
    larger.write_all_at(&content(&file), 0).unwrap();
    downloader
        .archives(&[archive(&larger)], 0, &mut quiet)
        .unwrap();
    assert_eq!(server.log()[1].range(), Some(have));
}

fn not_as_root() {
    let server = Server::new(|request| RELEASE.answer(request));
    let good = downloader(&config(vec![server.source()]));
    for (uid, gid) in [(0, NOBODY), (NOBODY, 0)] {
        let downloader = Downloader {
            user: User { uid, gid },
            ..good.clone()
        };
        let result = downloader.document(&TAG.parse().unwrap(), Ok::<_, Infallible>, &mut quiet);
        assert!(matches!(result, Err(Error::Start(_))));
    }
    // It checks for itself. The last one lacks nothing.
    for (command, expected) in [
        ("exec P", "not_confined"),
        (
            "exec prlimit --fsize=9 setpriv --no-new-privs P",
            "not_confined",
        ),
        (
            "exec prlimit --fsize=9 setpriv --reuid=9 --regid=9 --clear-groups P",
            "not_confined",
        ),
        (
            "exec prlimit --fsize=9 setpriv --bounding-set=-all --inh-caps=-all --no-new-privs P",
            "not_confined",
        ),
        (
            "exec setpriv --reuid=9 --regid=9 --clear-groups --no-new-privs P",
            "not_confined",
        ),
        (
            "exec prlimit --fsize=9 setpriv --euid=9 --regid=9 --clear-groups --no-new-privs P",
            "not_confined",
        ),
        (
            "exec prlimit --fsize=9 setpriv --reuid=9 --regid=9 --clear-groups --inh-caps=+chown --ambient-caps=+chown --no-new-privs P",
            "not_confined",
        ),
        (
            "exec prlimit --fsize=9 setpriv --reuid=9 --regid=9 --clear-groups --no-new-privs P",
            "ready",
        ),
    ] {
        let output = Command::new("sh")
            .args(["-c", &command.replace(" P", &format!(" {PROGRAM}"))])
            .stdin(Stdio::null())
            .output()
            .unwrap();
        let answer =
            String::from_utf8_lossy(output.stdout.get(5..).unwrap_or_default()).into_owned();
        assert_eq!(answer, format!("\"{expected}\""), "{command}: {output:?}");
    }
    assert!(server.log().is_empty());
}

fn the_credentials_of_somebody_else() {
    let load = |owner, mode| {
        let path = credentials(Path::new("/work"), &["example.com"]);
        fs::set_permissions(&path, Permissions::from_mode(mode)).unwrap();
        chown(&path, Some(owner), Some(owner)).unwrap();
        let result = Settings::load(&Config {
            credentials_file: Some(path.clone()),
            ..config(vec![Server::new(|_| Reply::status(404)).source()])
        });
        fs::remove_file(path).unwrap();
        result.is_ok()
    };
    assert!(load(0, 0o600));
    assert!(load(0, 0o400));
    assert!(!load(NOBODY, 0o600));
    assert!(!load(0, 0o640));
    assert!(!load(0, 0o604));
}

fn dying_parent(port: u16) {
    let source = Source {
        repository: format!("127.0.0.1:{port}/a").parse().unwrap(),
        plain_http: true,
        token_service: None,
    };
    let _ = downloader(&config(vec![source])).archives(&[archive(&staged("dying"))], 0, &mut quiet);
}

fn it_dies_with_its_parent() {
    let stall = |request: &Request| Reply {
        stall: Some(1000),
        ..RELEASE.answer(request)
    };
    let server = Server::new(stall);
    let mut parent = Command::new(std::env::current_exe().unwrap())
        .args(["dying-parent", &server.port.to_string()])
        .spawn()
        .unwrap();
    let wait_for = |count| {
        let there = (0..100).any(|_| {
            std::thread::sleep(Duration::from_millis(20));
            downloaders().len() == count
        });
        assert!(there, "{:?}", downloaders());
    };
    wait_for(1);
    kill_process(Pid::from_child(&parent), Signal::KILL).unwrap();
    parent.wait().unwrap();
    wait_for(0);
}
