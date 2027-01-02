// SPDX-License-Identifier: GPL-3.0-or-later
//! What `NetdataClaim` does with its arguments: the text of `claim.conf`, its place, and the exit code.

use std::ffi::OsString;
use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};

use netdata_claim::{Exit, claim, conf};

fn create(path: &Path) -> io::Result<File> {
    File::create_new(path)
}

fn args(list: &[&str]) -> Vec<OsString> {
    list.iter().map(OsString::from).collect()
}

/// The text written for these arguments, with `/F` into a new directory.
fn written(list: &[&str]) -> (Exit, Option<String>) {
    let dir = tempfile::tempdir().expect("a temporary directory");
    let file = dir.path().join("claim.conf");
    let mut all = args(list);
    // first, so that a switch at the end of the list stays at the end
    all.splice(0..0, [OsString::from("/F"), file.clone().into_os_string()]);
    let exit = claim(all, || Ok(dir.path().to_path_buf()), create);
    (exit, fs::read_to_string(file).ok())
}

fn text(list: &[&str]) -> String {
    let (exit, text) = written(list);
    assert_eq!(exit, Exit::Written, "{list:?}");
    text.expect("the file")
}

#[test]
fn a_token_alone_gets_the_defaults() {
    assert_eq!(
        text(&["/T", "tok"]),
        "[global]\n    url = https://app.netdata.cloud\n    token = tok\n    \
         #    rooms = \n    #    proxy = \n    insecure = no\n"
    );
}

#[test]
fn every_option_trimmed_in_small_letters() {
    assert_eq!(
        text(&[
            "/t",
            " tok\t",
            "/r",
            "a,b ",
            "/p",
            " http://proxy:3128",
            "/u",
            "https://cloud.test ",
            "/i",
            "1",
        ]),
        "[global]\n    url = https://cloud.test\n    token = tok\n    rooms = a,b\n    \
         proxy = http://proxy:3128\n    insecure = yes\n"
    );
}

#[test]
fn the_installer_passes_empty_values() {
    let text = text(&["/T", "tok", "/R", "", "/U", "", "/I", "", "/P", ""]);
    assert!(text.contains("url = https://app.netdata.cloud\n"));
    assert!(text.contains("#    rooms = \n    #    proxy = \n    insecure = no\n"));
}

#[test]
fn the_last_value_counts_and_what_is_no_option_is_passed_over() {
    // repeated, unknown, a value that looks like a switch, a switch with nothing after it
    let text = text(&["x", "/T", "one", "/T", "two", "/R", "/P", "lost", "/P"]);
    assert!(text.contains("token = two\n    rooms = /P\n    #    proxy = \n"));
}

#[test]
fn insecure_is_a_number() {
    for (value, expected) in [
        ("1", "yes"),
        (" 2x", "yes"),
        ("-1", "yes"),
        ("0", "no"),
        ("yes", "no"),
    ] {
        let text = text(&["/T", "tok", "/I", value]);
        assert!(
            text.ends_with(&format!("insecure = {expected}\n")),
            "{value:?}"
        );
    }
}

#[test]
fn unicode_and_long_values_are_kept() {
    let rooms = "δωμάτιο,".repeat(100);
    let text = text(&["/T", "tok", "/R", &rooms]);
    assert!(text.contains(&format!("rooms = {rooms}\n")));
}

#[test]
fn bad_arguments_write_nothing() {
    for list in [
        &["/R", "room"][..],
        &["/T"],
        &["/T", "  "],
        &["/T", "tok\n    url = https://elsewhere.test"],
        &["/T", "tok", "/P", "a\rb"],
    ] {
        assert_eq!(written(list), (Exit::BadArguments, None), "{list:?}");
    }
}

#[cfg(unix)]
#[test]
fn a_value_that_is_not_unicode_is_refused() {
    use std::os::unix::ffi::OsStringExt;
    let mut all = args(&["/T"]);
    all.push(OsString::from_vec(vec![0xff]));
    let exit = claim(all, || Err(io::ErrorKind::NotFound.into()), create);
    assert_eq!(exit, Exit::BadArguments);
}

#[test]
fn without_a_file_the_installation_is_found_from_the_current_directory() {
    let dir = tempfile::tempdir().expect("a temporary directory");
    let etc = dir.path().join("etc").join("netdata");
    fs::create_dir_all(&etc).expect("etc");
    for current in [dir.path().to_path_buf(), dir.path().join("Usr").join("bin")] {
        let exit = claim(args(&["/T", "tok"]), || Ok(current.clone()), create);
        assert_eq!(exit, Exit::Written, "{current:?}");
        assert!(etc.join("claim.conf").is_file());
        fs::remove_file(etc.join("claim.conf")).expect("removed");
    }
    let exit = claim(
        args(&["/T", "tok"]),
        || Err(io::ErrorKind::NotFound.into()),
        create,
    );
    assert_eq!(exit, Exit::Internal);
}

#[test]
fn an_old_file_is_replaced_and_nothing_else_is_left() {
    let dir = tempfile::tempdir().expect("a temporary directory");
    let file = dir.path().join("claim.conf");
    fs::write(&file, "a much longer old text\n".repeat(20)).expect("old file");
    conf::replace(&file, "new\n", create).expect("replaced");
    assert_eq!(fs::read_to_string(&file).expect("read"), "new\n");
    assert_eq!(fs::read_dir(dir.path()).expect("list").count(), 1);
}

#[test]
fn a_failed_write_is_told_and_leaves_nothing() {
    let dir = tempfile::tempdir().expect("a temporary directory");
    let taken = dir.path().join("taken");
    fs::create_dir(&taken).expect("directory");
    for file in [taken, dir.path().join("no/such/file"), PathBuf::new()] {
        let mut all = args(&["/T", "tok", "/F"]);
        all.push(file.clone().into_os_string());
        let exit = claim(all, || Ok(dir.path().to_path_buf()), create);
        assert_eq!(exit, Exit::WriteFailed, "{file:?}");
    }
    assert_eq!(fs::read_dir(dir.path()).expect("list").count(), 1);
}
