// SPDX-License-Identifier: GPL-3.0-or-later
//! What [`Pinned`] promises on every system: what is done, is done to the object that was looked at.

use std::fs;
use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
use std::os::unix::net::UnixListener;
use std::path::Path;

use nix::sys::stat::{Mode, SFlag};

use crate::unix::Pinned;

const KINDS: [&str; 5] = ["file", "directory", "link", "fifo", "socket"];

fn make(kind: &str, path: &Path) {
    match kind {
        "file" => fs::write(path, "").unwrap(),
        "directory" => fs::create_dir(path).unwrap(),
        "link" => symlink("nowhere", path).unwrap(),
        "fifo" => nix::unistd::mkfifo(path, Mode::S_IRWXU).unwrap(),
        _ => drop(UnixListener::bind(path).unwrap()),
    }
}

/// A group of this user that new files do not get, so that everybody can see a change of the owner.
fn other_group(dir: &Path) -> Option<u32> {
    let usual = fs::metadata(dir).unwrap().gid();
    // root can give a file any group
    if nix::unistd::geteuid().is_root() {
        return Some(usual + 1);
    }
    let name = nix::unistd::User::from_uid(nix::unistd::getuid())
        .ok()??
        .name;
    let own = nix::unistd::getegid().as_raw();
    let groups = crate::unix::groups_of(&std::ffi::CString::new(name).ok()?, own).ok()?;
    groups.into_iter().find(|group| *group != usual)
}

#[test]
fn a_swap_of_the_name_changes_nothing_else() {
    let dir = tempfile::tempdir().unwrap();
    let group = other_group(dir.path());
    if !nd_test::has("second group of this user", group.is_some()) {
        return;
    }
    let group = group.unwrap();
    let at = |name: &str| dir.path().join(name);
    let group_of = |name: &str| fs::symlink_metadata(at(name)).unwrap().gid();
    let open = fs::File::open(dir.path()).unwrap();
    for kind in KINDS {
        make(kind, &at(kind));
        let usual = group_of(kind);
        let (pinned, stat) = Pinned::at(&open, kind).unwrap();
        assert_eq!(stat.st_ino, fs::symlink_metadata(at(kind)).unwrap().ino());

        fs::rename(at(kind), at("moved")).unwrap();
        make(kind, &at(kind));
        let uid = nix::unistd::getuid().as_raw();
        pinned.set_owner(uid, group).unwrap();
        assert_eq!(
            (group_of("moved"), group_of(kind)),
            (group, usual),
            "{kind}"
        );

        // the name leads to a link now: what was looked at still is what is meant
        match kind {
            "directory" => fs::remove_dir(at("moved")).unwrap(),
            _ => fs::remove_file(at("moved")).unwrap(),
        }
        symlink(at(kind), at("moved")).unwrap();
        let _ = pinned.set_owner(uid, group);
        assert_eq!(
            (group_of("moved"), group_of(kind)),
            (usual, usual),
            "{kind}"
        );
        fs::remove_file(at("moved")).unwrap();
    }
}

#[test]
fn only_the_socket_that_was_seen_is_opened_to_all() {
    let dir = tempfile::tempdir().unwrap();
    let at = |name: &str| dir.path().join(name);
    let open = fs::File::open(dir.path()).unwrap();
    for name in ["old", "new"] {
        make("socket", &at(name));
        fs::set_permissions(at(name), fs::Permissions::from_mode(0o600)).unwrap();
    }
    let (pinned, _) = Pinned::at(&open, "old").unwrap();
    fs::rename(at("old"), at("moved")).unwrap();
    fs::rename(at("new"), at("old")).unwrap();
    pinned.open_to_all().unwrap();
    let mode = |name: &str| fs::metadata(at(name)).unwrap().mode() & 0o777;
    assert_eq!((mode("moved"), mode("old")), (0o666, 0o600));
}

#[test]
fn a_look_follows_no_link_and_needs_no_rights() {
    let dir = tempfile::tempdir().unwrap();
    let at = |name: &str| dir.path().join(name);
    let open = fs::File::open(dir.path()).unwrap();
    let kind = |mode| SFlag::from_bits_truncate(mode) & SFlag::S_IFMT;
    for name in KINDS {
        make(name, &at(name));
    }
    let (link, stat) = Pinned::at(&open, "link").unwrap();
    assert_eq!(kind(stat.st_mode), SFlag::S_IFLNK);
    assert_eq!(link.read_link().unwrap(), Path::new("nowhere"));
    assert!(link.into_directory().is_err());

    for name in ["file", "directory"] {
        fs::set_permissions(at(name), fs::Permissions::from_mode(0o000)).unwrap();
        let (closed, stat) = Pinned::at(&open, name).unwrap();
        assert_eq!(stat.st_mode & 0o777, 0);
        closed.set_owner(stat.st_uid, stat.st_gid).unwrap();
    }
    assert_eq!(
        Pinned::at(&open, "none").unwrap_err().kind(),
        std::io::ErrorKind::NotFound
    );
    let (_, stat) = Pinned::at(&open, "/dev/null").unwrap();
    assert_eq!(kind(stat.st_mode), SFlag::S_IFCHR);
}

#[test]
fn a_directory_leads_on() {
    let dir = tempfile::tempdir().unwrap();
    fs::create_dir(dir.path().join("inner")).unwrap();
    fs::write(dir.path().join("inner/file"), "").unwrap();
    let (root, stat) = Pinned::root().unwrap();
    assert_eq!(stat.st_ino, fs::metadata("/").unwrap().ino());
    let root = root.into_directory().unwrap();
    assert!(Pinned::at(&root, "usr").is_ok());

    let open = fs::File::open(dir.path()).unwrap();
    let inner = Pinned::at(&open, "inner").unwrap().0;
    assert!(!inner.has_hidden_rights());
    let inner = inner.into_directory().unwrap();
    assert!(Pinned::at(&inner, "file").is_ok());
}
