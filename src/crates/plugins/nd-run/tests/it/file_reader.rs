// SPDX-License-Identifier: GPL-3.0-or-later
//! `nd-run --file-reader` as its caller sees it.

use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::process::Output;

use crate::{ND_RUN, nd_run, output_of};

fn read(arguments: &[&str]) -> Output {
    output_of(nd_run(&["--file-reader"]).args(arguments))
}

#[track_caller]
fn check(output: &Output, result: &str, stdout: &[u8]) {
    assert_eq!(
        String::from_utf8_lossy(&output.stderr),
        format!("NDFILE {result}\n")
    );
    assert_eq!(output.status.code(), Some(i32::from(result != "0 0")));
    assert!(output.stdout == stdout, "{} bytes", output.stdout.len());
}

#[test]
fn content_and_limits() {
    let directory = tempfile::tempdir().expect("a directory");
    let path = directory.path().join("with space\nand line");
    let data: Vec<u8> = (0..=255).cycle().take(100_000).collect();
    fs::write(&path, &data).expect("a file");
    let path = path.to_str().expect("text");

    check(&read(&["read", "regular", "0", path]), "0 0", &data);
    check(&read(&["read", "regular", "100000", path]), "0 0", &data);
    check(&read(&["read", "regular", "99999", path]), "6 0", b"");
    let output = read(&["read", "stream", "99999", path]);
    assert!(output.stderr == b"NDFILE 6 0\n" && output.stdout.len() <= 99_999);
}

#[test]
fn what_is_no_regular_file() {
    let directory = tempfile::tempdir().expect("a directory");
    let pipe = directory.path().join("pipe");
    nix::unistd::mkfifo(&pipe, nix::sys::stat::Mode::S_IRWXU).expect("a pipe");
    check(
        &read(&["read", "regular", "0", pipe.to_str().expect("text")]),
        "5 0",
        b"",
    );
    check(&read(&["read", "regular", "0", "/"]), "5 0", b"");
    check(&read(&["read", "regular", "0", "/dev/null"]), "5 0", b"");
    check(&read(&["read", "stream", "0", "/dev/null"]), "0 0", b"");
    check(
        &read(&["read", "stream", "0", "/"]),
        &format!("3 {}", libc::EISDIR),
        b"",
    );
}

#[test]
fn errors_do_not_name_the_file() {
    let directory = tempfile::tempdir().expect("a directory");
    let path = directory.path().join("secret");
    let name = path.to_str().expect("text");
    check(
        &read(&["read", "regular", "0", name]),
        &format!("1 {}", libc::ENOENT),
        b"",
    );
    check(&read(&["stat", name]), &format!("2 {}", libc::ENOENT), b"");
    let is_user = !nix::unistd::geteuid().is_root();
    if nd_test::has("user other than root", is_user) {
        fs::write(&path, "x").expect("a file");
        fs::set_permissions(&path, fs::Permissions::from_mode(0o000)).expect("a mode");
        check(
            &read(&["read", "regular", "0", name]),
            &format!("1 {}", libc::EACCES),
            b"",
        );
    }
    let output = read(&["read", "regular", "x", name]);
    assert_eq!(output.status.code(), Some(1));
    let message = String::from_utf8_lossy(&output.stderr);
    assert!(
        !message.contains("NDFILE") && !message.contains("secret"),
        "{message}"
    );
}

#[test]
fn modification_time_of_the_target_of_a_link() {
    let directory = tempfile::tempdir().expect("a directory");
    let (file, link) = (directory.path().join("file"), directory.path().join("link"));
    let time = std::time::UNIX_EPOCH + std::time::Duration::new(1_700_000_000, 123_456_789);
    fs::File::create(&file)
        .and_then(|file| file.set_modified(time))
        .expect("a file");
    symlink(&file, &link).expect("a link");
    let link = link.to_str().expect("text");
    check(&read(&["stat", link]), "0 0", b"1700000000 123456789\n");
}

#[test]
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn files_that_the_caller_left_open_are_closed() {
    let (path, error) = if cfg!(target_os = "linux") {
        ("/proc/self/fd/7", libc::ENOENT)
    } else {
        ("/dev/fd/7", libc::EBADF)
    };
    let script = format!("exec \"$0\" --file-reader read stream 100000 {path} 7</etc/passwd");
    let output = output_of(std::process::Command::new("sh").args(["-c", &script, ND_RUN]));
    check(&output, &format!("1 {error}"), b"");
}
