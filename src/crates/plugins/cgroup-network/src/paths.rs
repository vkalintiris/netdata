// SPDX-License-Identifier: GPL-3.0-or-later
//! Which paths of the caller are accepted. A refusal does not say why: the answer would tell the caller about files
//! that only root can see.

use std::{
    ffi::OsString,
    os::{fd::OwnedFd, unix::ffi::OsStrExt},
    path::{Path, PathBuf},
};

use nix::{
    fcntl::{OFlag, open},
    sys::{
        stat::Mode,
        statfs::{
            CGROUP_SUPER_MAGIC, CGROUP2_SUPER_MAGIC, FUSE_SUPER_MAGIC, FsType, PROC_SUPER_MAGIC,
            SYSFS_MAGIC,
        },
    },
};

use crate::files;

/// cgroup v1 or v2, or FUSE, which is how lxcfs shows cgroups to a container.
pub fn holds_cgroups(kind: FsType) -> bool {
    kind == CGROUP_SUPER_MAGIC || kind == CGROUP2_SUPER_MAGIC || kind == FUSE_SUPER_MAGIC
}

/// The canonical path of a directory on an accepted file system. Only this path is to be used afterwards.
pub fn directory(path: &Path, accept: files::Accept) -> Option<PathBuf> {
    accepted_text(path)?;
    let canonical = path.canonicalize().ok()?;
    accepted_text(&canonical)?;
    files::directory(&canonical, accept).ok()?;
    Some(canonical)
}

/// An absolute path without `..`, of the characters that names of cgroups have. None of them ends a quoted word of a
/// shell or starts an expansion in it. `\xHH` is how systemd escapes names of units.
fn accepted_text(path: &Path) -> Option<()> {
    let path = path.as_os_str().as_bytes();
    let mut rest = path;
    while let Some((byte, after)) = rest.split_first() {
        rest = match (byte, after) {
            (b'\\', [b'x', high, low, after @ ..])
                if high.is_ascii_hexdigit() && low.is_ascii_hexdigit() =>
            {
                after
            }
            (byte, after) if byte.is_ascii_alphanumeric() || b"/ -_.,@".contains(byte) => after,
            _ => return None,
        };
    }
    let parent = path.split(|byte| *byte == b'/').any(|part| part == b"..");
    (path.starts_with(b"/") && !parent).then_some(())
}

/// Where the host is seen.
pub struct Host {
    /// `NETDATA_HOST_PREFIX`; empty when the host is what this process sees.
    pub prefix: PathBuf,
    /// Its `/proc`.
    pub proc: OwnedFd,
}

impl Host {
    /// A prefix must hold a procfs and a sysfs, neither of them behind a symbolic link. When the program has rights
    /// that its caller may not have (`privileged`), the path to the prefix must also be one that only root can change:
    /// namespaces found below it are entered.
    pub fn new(prefix: OsString, privileged: bool) -> Option<Self> {
        let prefix = PathBuf::from(prefix);
        let procfs: files::Accept = |kind| kind == PROC_SUPER_MAGIC;
        if prefix.as_os_str().is_empty() {
            let proc = files::directory(Path::new("/proc"), procfs).ok()?;
            return Some(Self { prefix, proc });
        }
        accepted_text(&prefix)?;
        let base = if privileged {
            nd_sys::unix::open_directory_of_root(&prefix)?
        } else {
            let flags = OFlag::O_PATH | OFlag::O_CLOEXEC | OFlag::O_DIRECTORY;
            open(&prefix, flags, Mode::empty()).ok()?
        };
        files::directory_below(&base, "sys", |kind| kind == SYSFS_MAGIC).ok()?;
        let proc = files::directory_below(&base, "proc", procfs).ok()?;
        Some(Self { prefix, proc })
    }
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::symlink;

    use crate::test_support::tree;

    use super::*;

    fn text(path: &str) -> bool {
        accepted_text(Path::new(path)).is_some()
    }

    #[test]
    fn paths_of_real_cgroups_are_accepted() {
        for path in [
            "/sys/fs/cgroup/system.slice/docker-0a1b.scope",
            "/sys/fs/cgroup/machine.slice/machine-qemu\\x2d1\\x2dvm.scope",
            "/sys/fs/cgroup/machines.slice/systemd-nspawn@a.service",
            "/sys/fs/cgroup/lxc/a b,c..d",
        ] {
            assert!(text(path), "{path}");
        }
    }

    #[test]
    fn what_a_shell_or_a_parent_directory_could_use_is_refused() {
        for path in [
            "relative/path",
            "",
            "/a/../b",
            "/a/..",
            "/a'b",
            "/a\"b",
            "/a;b",
            "/a$(b)",
            "/a`b`",
            "/a|b",
            "/a\nb",
            "/a*",
            "/a:b",
            "/a\\b",
            "/a\\x2",
            "/a\\xzz",
            "/caf\u{e9}",
        ] {
            assert!(!text(path), "{path:?}");
        }
    }

    #[test]
    fn a_directory_is_named_by_its_canonical_path() {
        let any: files::Accept = |_| true;
        let dir = tree(&[("real/file", "")]);
        let link = dir.path().join("link");
        symlink(dir.path().join("real"), &link).unwrap();
        let real = dir.path().join("real").canonicalize().unwrap();
        assert_eq!(directory(&link, any), Some(real));
        assert_eq!(directory(&dir.path().join("real/file"), any), None);
        assert_eq!(directory(&dir.path().join("none"), any), None);
        // what a link leads to is checked like the name itself
        let odd = dir.path().join("a;b");
        std::fs::create_dir(&odd).unwrap();
        symlink(&odd, dir.path().join("fine")).unwrap();
        assert_eq!(directory(&dir.path().join("fine"), any), None);
    }

    #[test]
    fn only_cgroups_are_cgroups() {
        let dir = tree(&[]);
        assert_eq!(directory(dir.path(), holds_cgroups), None);
        assert_eq!(directory(Path::new("/proc"), holds_cgroups), None);
    }

    #[test]
    fn a_host_prefix_needs_procfs_and_sysfs() {
        assert!(Host::new(OsString::new(), true).is_some());
        let empty = tree(&[("proc/x", ""), ("sys/x", "")]);
        assert!(Host::new(empty.path().into(), false).is_none());
        let links = tree(&[]);
        symlink("/proc", links.path().join("proc")).unwrap();
        symlink("/sys", links.path().join("sys")).unwrap();
        assert!(Host::new(links.path().into(), false).is_none());
    }

    #[test]
    fn with_more_rights_than_the_caller_a_directory_of_a_user_is_no_prefix() {
        // of the caller, below a directory that everybody can write to
        let dir = tree(&[]);
        assert!(Host::new(dir.path().into(), true).is_none());
    }
}
