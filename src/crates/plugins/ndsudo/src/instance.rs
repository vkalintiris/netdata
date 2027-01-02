// SPDX-License-Identifier: GPL-3.0-or-later
//! The value of `varnishstat -n`: the name of an instance, which varnish looks up in its own directory, or the path of
//! the instance's directory.
//!
//! `varnishstat` runs as root and trusts what it finds in that directory. So a name must not lead out of varnish's own
//! directory, and a path is accepted only under two conditions:
//!
//! - the caller can change neither the directory nor any above it;
//! - nobody can put another directory in its place after the check: those above it can be changed only by root and by the
//!   owner of the instance, whom `varnishstat` trusts anyway. `varnishstat` takes no descriptor, only a path, so what
//!   was checked must stay what the path means.
//!
//! This runs while root is laid down: the caller learns nothing about paths that it cannot see by itself.

use std::fs;
use std::os::fd::OwnedFd;
use std::path::{Path, PathBuf};

use nix::errno::Errno;
use nix::fcntl::{AtFlags, OFlag, open, openat};
use nix::sys::stat::{Mode, fstat};
use nix::unistd::{AccessFlags, Uid, faccessat, getuid};

use crate::platform;

/// Returns what `varnishstat` gets: the name, or the path without links; or why the value is refused.
pub fn checked(value: &str) -> Result<String, String> {
    // Packages give Varnish's own directory to its user, while a varnishd started by root makes the instances in it as
    // root. The rule about the directories above would refuse these paths. They mean the same as the name, so they are
    // taken for it: varnishstat then finds the directory by itself, as it does for a caller that gives the name.
    let value = platform::VARNISH_DIRECTORY
        .and_then(|directory| value.strip_prefix(directory)?.strip_prefix('/'))
        .filter(|name| !name.is_empty() && !name.contains('/'))
        .unwrap_or(value);
    if !value.contains('/') {
        return match value {
            "." | ".." => Err("must not be '.' or '..'".into()),
            name => Ok(name.to_owned()),
        };
    }
    if !value.starts_with('/') {
        return Err("must be an instance name without '/' or an absolute path".into());
    }
    let refuse = |why: &str| format!("{why} (from '{value}')");

    let path = fs::canonicalize(value).map_err(|error| {
        let why = Errno::from_raw(error.raw_os_error().unwrap_or(0)).desc();
        refuse(&format!("cannot be resolved: {why}"))
    })?;
    if let Err((directory, why)) = check_directories(&path, getuid()) {
        return Err(refuse(&format!(
            "is not trusted: '{}' {why}",
            directory.display()
        )));
    }
    path.into_os_string()
        .into_string()
        .map_err(|_| refuse("leads to a path that is not text"))
}

/// Checks `path`, which has no links, and all directories above it. Returns the one that is not good, and why.
///
/// It goes down from the root, and opens each directory from the descriptor of the one before, without following a
/// link. All questions are about the open directory, not about what its name means a moment later.
fn check_directories(path: &Path, caller: Uid) -> Result<(), (PathBuf, &'static str)> {
    let flags = platform::LOOK_AT | OFlag::O_DIRECTORY | OFlag::O_NOFOLLOW | OFlag::O_CLOEXEC;
    let refuse = |path: &Path, why| (path.to_owned(), why);

    let mut name = PathBuf::from("/");
    let mut directory =
        open(&name, flags, Mode::empty()).map_err(|_| refuse(&name, "cannot be opened"))?;
    let mut above = Vec::new();
    for part in path.components().skip(1) {
        let owner =
            check_directory(&directory, &name, false, caller).map_err(|why| refuse(&name, why))?;
        above.push((name.clone(), owner));

        name.push(part);
        directory = openat(&directory, part.as_os_str(), flags, Mode::empty()).map_err(
            |error| match error {
                Errno::EACCES => refuse(&name, "cannot be opened by the calling user"),
                _ => refuse(&name, "is not a directory"),
            },
        )?;
    }
    let owner_of_instance =
        check_directory(&directory, &name, true, caller).map_err(|why| refuse(&name, why))?;

    if caller.is_root() {
        return Ok(());
    }
    match above
        .into_iter()
        .find(|(_, owner)| !owner.is_root() && *owner != owner_of_instance)
    {
        Some((name, _)) => Err((
            name,
            "is owned by a user that is neither root nor the owner of the instance",
        )),
        None => Ok(()),
    }
}

/// Checks one open directory and returns its owner. `name` is only for the systems that have no other way to ask.
fn check_directory(
    directory: &OwnedFd,
    name: &Path,
    is_instance: bool,
    caller: Uid,
) -> Result<Uid, &'static str> {
    let status = fstat(directory).map_err(|_| "cannot be examined")?;
    let owner = Uid::from_raw(status.st_uid);
    if caller.is_root() {
        return Ok(owner); // It gains nothing from ndsudo.
    }
    if owner == caller {
        return Err("is owned by the calling user");
    }
    // This asks for the real user, which is the caller until the process becomes root.
    let may = |access| faccessat(directory, ".", access, AtFlags::empty());
    match may(AccessFlags::W_OK) {
        Ok(()) => return Err("is writable by the calling user"),
        // EPERM: an immutable directory, and only root can make one of another owner mutable again.
        Err(Errno::EACCES | Errno::EROFS | Errno::EPERM) => {}
        Err(_) => return Err("cannot be checked for write access"),
    }
    if !is_instance {
        if may(AccessFlags::X_OK).is_err() {
            return Err("is not searchable by the calling user");
        }
        let mode = Mode::from_bits_truncate(status.st_mode);
        if mode.intersects(Mode::S_IWGRP | Mode::S_IWOTH) {
            return Err("is writable by others than its owner");
        }
    }
    match platform::is_untrusted_filesystem(directory) {
        Ok(true) => return Err("is on an untrusted filesystem type"),
        Ok(false) => {}
        Err(_) => return Err("has an unknown filesystem type"),
    }
    if platform::may_have_hidden_rights(name) {
        return Err("has an access control list");
    }
    Ok(owner)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::{PermissionsExt, symlink};

    /// A user that owns nothing in the tests; what access() says is still about the user that runs them.
    fn stranger() -> Uid {
        Uid::from_raw(3_999_999)
    }

    #[test]
    fn names_stay_in_the_directory_of_varnish() {
        assert_eq!(checked("node1"), Ok("node1".into()));
        assert_eq!(checked("-node1"), Ok("-node1".into()));
        assert_eq!(checked(""), Ok(String::new()));
        for bad in [".", "..", "../x", "a/b", "./a"] {
            assert!(checked(bad).is_err(), "{bad}");
        }
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn a_path_in_the_directory_of_varnish_is_a_name() {
        assert_eq!(checked("/var/lib/varnish/node1"), Ok("node1".into()));
        assert_eq!(checked("/var/lib/varnish/-node1"), Ok("-node1".into()));
        for name in [".", ".."] {
            let path = format!("/var/lib/varnish/{name}");
            assert_eq!(checked(&path), Err("must not be '.' or '..'".into()));
        }
        // All others stay paths, which do not exist here.
        for path in [
            "x/y",
            "../varnish/no-such",
            "no-such/",
            "/no-such",
            "../no-such",
        ] {
            let refused = checked(&format!("/var/lib/varnish/{path}")).expect_err("a path");
            assert!(refused.contains("cannot be resolved"), "{path}: {refused}");
        }
        assert!(checked("/var/lib/varnish2/no-such").is_err());
    }

    #[test]
    fn paths_are_resolved() {
        let directory = tempfile::tempdir().expect("a directory");
        let link = directory.path().join("link");
        symlink("/usr/share", &link).expect("a link");
        let link = link.to_str().expect("text");
        assert_eq!(checked("/usr/share/../share"), Ok("/usr/share".into()));
        assert_eq!(checked(link), Ok("/usr/share".into()));

        let missing = checked("/usr/share/no-such-instance").expect_err("missing");
        assert!(
            missing.contains("cannot be resolved: No such file"),
            "{missing}"
        );
        let file = checked("/etc/passwd").expect_err("a file");
        // On macOS /etc is a link.
        assert!(file.contains("/etc/passwd' is not a directory"), "{file}");
    }

    #[test]
    fn directories_of_the_caller_are_refused() {
        if !nd_test::has("user other than root", !getuid().is_root()) {
            return;
        }
        let directory = tempfile::tempdir().expect("a directory");
        let path = directory.path().canonicalize().expect("a path");
        let check = |caller| {
            let open = OwnedFd::from(fs::File::open(&path).expect("the directory"));
            check_directory(&open, &path, true, caller)
        };
        assert_eq!(check(getuid()), Err("is owned by the calling user"));
        assert_eq!(check(stranger()), Err("is writable by the calling user"));
        assert!(checked(path.to_str().expect("text")).is_err());
        assert_eq!(
            check_directories(Path::new("/usr/share"), stranger()),
            Ok(())
        );
    }

    #[test]
    fn the_directory_nearest_to_the_root_is_named() {
        if !nd_test::has("user other than root", !getuid().is_root()) {
            return;
        }
        let directory = tempfile::tempdir().expect("a directory");
        let outer = directory.path().canonicalize().expect("a path");
        let inner = outer.join("inner");
        fs::create_dir(&inner).expect("a directory");
        let (refused, _) = check_directories(&inner, getuid()).expect_err("refused");
        assert_ne!(refused, inner);
    }

    #[test]
    fn directories_that_a_third_user_can_exchange_are_refused() {
        if !nd_test::has("user other than root", !getuid().is_root()) {
            return;
        }
        // The user of the tests is the third user here: it may write, but only by the bits of the group and the owner.
        let directory = tempfile::tempdir().expect("a directory");
        let path = directory.path().canonicalize().expect("a path");
        let check = |mode| {
            fs::set_permissions(&path, fs::Permissions::from_mode(mode)).expect("a mode");
            let open = OwnedFd::from(fs::File::open(&path).expect("the directory"));
            [false, true].map(|is_instance| check_directory(&open, &path, is_instance, stranger()))
        };
        // Its owner has no right to write, so access() denies it and the mode decides.
        assert_eq!(
            check(0o575),
            [Err("is writable by others than its owner"), Ok(getuid())]
        );
        assert_eq!(check(0o555), [Ok(getuid()), Ok(getuid())]);
    }

    #[test]
    fn links_are_not_followed_in_the_check() {
        let directory = tempfile::tempdir().expect("a directory");
        let link = directory
            .path()
            .canonicalize()
            .expect("a path")
            .join("link");
        symlink("/usr", &link).expect("a link");
        // With root as caller nothing but the way itself is checked.
        let result = check_directories(&link, Uid::from_raw(0));
        assert_eq!(result, Err((link, "is not a directory")));
    }
}
