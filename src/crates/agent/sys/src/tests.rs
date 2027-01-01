// SPDX-License-Identifier: GPL-3.0-or-later
//! What holds on every system.

use std::io;
use std::path::Path;

use crate::*;

#[test]
fn the_machine_is_known() {
    let memory = memory().unwrap();
    assert!(memory.total > 0 && memory.available <= memory.total);
    assert!(memory_in_reach().is_some_and(|m| m.total <= memory.total));
    assert!(physical_memory() > 0);
    assert!(cpus().is_some_and(|cpus| cpus > 0));
    assert!(!since_boot().is_zero());
    assert_eq!(interface_index("no such interface"), None);
    // what a container has of these is not known: they are asked for without a failure
    let _ = (boot_id(), machine_id().count());
}

#[test]
fn this_process_is_known() {
    let (stop, stopped) = std::sync::mpsc::channel::<()>();
    // the thread names itself, which can be after `spawn` returns
    let (tell, told) = std::sync::mpsc::channel();
    let other = std::thread::Builder::new()
        .name("OTHER[1]".into())
        .spawn(move || {
            crate::system::name_for_test("OTHER[1]");
            let mut buffer = [0; 32];
            let name = thread_name(&mut buffer).to_owned();
            tell.send((name, thread_id())).unwrap();
            stopped.recv().is_err()
        })
        .unwrap();
    let (name, id) = told.recv().unwrap();
    assert!(!is_single_threaded());
    let mut seen = Vec::new();
    threads(|thread| seen.push((thread.id, thread.name.to_owned())));
    assert!(seen.len() > 1);
    drop(stop);
    assert!(other.join().unwrap());
    assert_eq!(name, "OTHER[1]");
    assert!(seen.contains(&(u32::try_from(id).unwrap(), name)));

    let memory = memory_of_process();
    assert!(memory.resident.is_some_and(|bytes| bytes > 0));
    assert!(memory.threads.is_some_and(|threads| threads > 0));
    assert!(peak_memory() > 0);
    assert!(open_files().is_some_and(|files| files > 0));
    let (soft, hard) = open_files_limits().unwrap();
    assert!(soft > 0 && soft <= hard);
}

#[test]
fn a_directory_is_locked_once() {
    let dir = tempfile::tempdir().unwrap();
    let first = DirLock::take(dir.path()).unwrap().unwrap();
    // the test means nothing where the file system has no locks
    if first.unsupported().is_none() {
        assert!(DirLock::take(dir.path()).unwrap().is_none());
    }
    drop(first);
    assert!(DirLock::take(dir.path()).unwrap().is_some());
    assert!(DirLock::take(&dir.path().join("none")).is_err());
}

#[test]
fn a_place_in_a_file_is_read_and_written() {
    let file = tempfile::tempfile().unwrap();
    write_all_at(&file, b"0123456789", 5).unwrap();
    let mut some = [0; 4];
    read_exact_at(&file, &mut some, 11).unwrap();
    assert_eq!(&some, b"6789");
    let error = read_exact_at(&file, &mut some, 12).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::UnexpectedEof);
    assert_eq!(read_at(&file, &mut some, 13).unwrap(), 2);
    assert_eq!(read_at(&file, &mut some, 15).unwrap(), 0);
}

#[test]
fn the_space_of_a_missing_path_is_an_error() {
    assert!(free_space(Path::new(".")).is_ok());
    assert!(free_space(Path::new("no such path")).is_err());
}

#[test]
fn two_do_not_listen_at_one_address() {
    use socket2::{Domain, Socket, Type};

    let new = || Socket::new(Domain::IPV4, Type::STREAM, None).unwrap();
    let any: std::net::SocketAddr = "127.0.0.1:0".parse().unwrap();
    let first = new();
    reuse_closing_address(&first).unwrap();
    first.bind(&any.into()).unwrap();
    first.listen(1).unwrap();
    let address = first.local_addr().unwrap();
    let take = |socket: Socket| {
        socket.bind(&address)?;
        socket.listen(1)
    };
    let polite = new();
    reuse_closing_address(&polite).unwrap();
    assert!(take(polite).is_err());
    // with this option Windows gives an address to several, unless the first one said no
    let rude = new();
    rude.set_reuse_address(true).unwrap();
    assert!(take(rude).is_err());
}

extern "C" fn leave_a_file() {
    if let Some(path) = std::env::var_os("ND_SYS_TEST_LEAVES") {
        let _ = std::fs::write(path, "");
    }
}

/// Does something only as the child of the next one.
#[test]
fn ends_as_the_parent_wants() {
    let Some(ending) = std::env::var_os("ND_SYS_TEST_ENDS") else {
        return;
    };
    assert!(at_exit(leave_a_file));
    if ending == "now" {
        exit_now(7);
    }
}

#[test]
fn handlers_are_called_unless_it_ends_at_once() {
    let dir = tempfile::tempdir().unwrap();
    for (ending, code) in [("usual", 0), ("now", 7)] {
        let left = dir.path().join(ending);
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "tests::ends_as_the_parent_wants"])
            .env("ND_SYS_TEST_ENDS", ending)
            .env("ND_SYS_TEST_LEAVES", &left)
            .stdout(std::process::Stdio::null())
            .status()
            .unwrap();
        assert_eq!(status.code(), Some(code));
        assert_eq!(left.exists(), ending == "usual");
    }
}
