// SPDX-License-Identifier: GPL-3.0-or-later
//! The reader over a tree of files that stands for `/proc`.

use std::{fs, os::unix::fs::symlink};

use tempfile::TempDir;

use super::*;
use crate::files::{Descriptors, FileKind, OpenFiles};

fn tree(files: &[(&str, &[u8])]) -> (TempDir, Linux) {
    let root = tempfile::tempdir().unwrap();
    for (path, text) in files {
        let path = root.path().join("proc").join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }
    let linux = Linux::new(root.path(), false).unwrap();
    (root, linux)
}

#[test]
fn processes_are_directories_with_a_number() {
    let (_root, mut linux) = tree(&[
        ("12/stat", b""),
        ("4194303/stat", b""),
        ("self2/stat", b""),
        ("99999999999/stat", b""),
        ("meminfo", b"MemTotal: 2 kB\n"),
        ("stat", b"cpu  1 2 3 4\ncpu0 1 2 3 4\ncpu1 0 0 0 0\n"),
    ]);
    let mut ids = Vec::new();
    linux.processes(&mut ids).unwrap();
    ids.sort_unstable();
    assert_eq!(ids, [12, 4_194_303]);
    assert_eq!(linux.total_memory(), 2048);
    let (time, processors) = linux.cpu().unwrap().unwrap();
    assert_eq!((time.user, processors), (3, 2));
}

#[test]
fn arguments_are_read() {
    let (_root, linux) = tree(&[
        ("1/cmdline", b"/bin/sh\0-c\0a b\0"),
        ("2/cmdline", &[b'a'; FILE_MAX + 1]),
        ("3/cmdline", b""),
    ]);
    let read = linux.arguments_reader();
    assert_eq!(&*read(&1).unwrap(), b"/bin/sh\0-c\0a b\0");
    assert_eq!(read(&2).unwrap().len(), FILE_MAX);
    assert_eq!(&*read(&3).unwrap(), b"");
    assert_eq!(read(&4).unwrap_err().kind(), io::ErrorKind::NotFound);
}

#[test]
fn a_file_without_an_owner_is_an_error() {
    let (_root, mut linux) = tree(&[("1/status", b"Name:\ta\n"), ("1/stat", b"")]);
    assert_eq!(
        linux.status(1).unwrap_err().kind(),
        io::ErrorKind::InvalidData
    );
    assert_eq!(
        linux.stat(1).unwrap_err().kind(),
        io::ErrorKind::InvalidData
    );
}

#[test]
fn open_files_are_links() {
    let (root, mut linux) = tree(&[("1/stat", b"")]);
    let fd = root.path().join("proc/1/fd");
    fs::create_dir(&fd).unwrap();
    for (number, target) in [
        ("0", "/dev/null"),
        ("1", "pipe:[5]"),
        ("2", "pipe:[5]"),
        ("10", "socket:[7]"),
        ("11", "anon_inode:[eventpoll]"),
    ] {
        symlink(target, fd.join(number)).unwrap();
    }
    let (mut files, mut found) = (OpenFiles::new(60, 1), Descriptors::default());
    linux.open_files(1, &mut files.walk(&mut found)).unwrap();
    let counts = found.counts;
    assert_eq!(
        (
            counts.of(FileKind::File as usize),
            counts.of(FileKind::Pipe as usize),
            counts.of(FileKind::Socket as usize)
        ),
        (1, 2, 1)
    );
    assert_eq!(
        (counts.of(FileKind::EventPoll as usize), counts.sum()),
        (1, 5)
    );
    assert_eq!(files.len(), 4);
    assert!(
        linux
            .open_files(2, &mut files.walk(&mut Descriptors::default()))
            .is_err()
    );
}

#[test]
fn this_process_can_be_read_here() {
    let Ok(mut linux) = Linux::new(Path::new(""), false) else {
        return;
    };
    linux.begin_scan().unwrap();
    let id = std::process::id();
    let started = linux.stat(id).unwrap().started;
    assert!(started <= linux.uptime());
    assert_eq!(
        linux.status(id).unwrap().user,
        nix::unistd::geteuid().as_raw()
    );
    let mut ids = Vec::new();
    linux.processes(&mut ids).unwrap();
    assert!(ids.contains(&id));
}
