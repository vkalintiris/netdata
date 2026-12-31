// SPDX-License-Identifier: GPL-3.0-or-later
//! Which paths of the caller are accepted. A refusal does not say why: the answer would tell the caller about files
//! that only root can see.

use std::{
    ffi::OsString,
    os::{fd::OwnedFd, unix::ffi::OsStrExt},
    path::{Component, Path, PathBuf},
};

use nix::{
    fcntl::{OFlag, open, openat},
    sys::{
        stat::{Mode, fstat},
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

/// A handle of the directory `prefix`, as seen below `root`.
///
/// With an `owner`, every directory from `root` to the end must belong to it and be writable by nobody else, and none
/// may be a symbolic link: then only the owner can change what the path leads to. Each is checked on its own handle,
/// and the next one is opened from it.
fn open_prefix(root: &Path, prefix: &Path, owner: Option<u32>) -> Option<OwnedFd> {
    let flags = OFlag::O_PATH | OFlag::O_CLOEXEC | OFlag::O_DIRECTORY;
    let below = prefix.strip_prefix("/").ok()?;
    let Some(owner) = owner else {
        return open(&root.join(below), flags, Mode::empty()).ok();
    };
    let is_of_owner = |directory: &OwnedFd| {
        let status = fstat(directory).ok()?;
        (status.st_uid == owner && status.st_mode & 0o022 == 0).then_some(())
    };
    let mut directory = open(root, flags, Mode::empty()).ok()?;
    is_of_owner(&directory)?;
    for part in below.components() {
        let Component::Normal(name) = part else {
            return None;
        };
        directory = openat(&directory, name, flags | OFlag::O_NOFOLLOW, Mode::empty()).ok()?;
        is_of_owner(&directory)?;
    }
    Some(directory)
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
        let base = open_prefix(Path::new("/"), &prefix, privileged.then_some(0))?;
        files::directory_below(&base, "sys", |kind| kind == SYSFS_MAGIC).ok()?;
        let proc = files::directory_below(&base, "proc", procfs).ok()?;
        Some(Self { prefix, proc })
    }
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::{PermissionsExt, symlink};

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

    /// The tree of a container, `/host/proc` and `/host/sys`, made up below a directory that stands for `/`.
    fn container() -> (tempfile::TempDir, u32) {
        let root = tree(&[("host/proc/x", ""), ("host/sys/x", "")]);
        for path in ["", "host", "host/proc", "host/sys"] {
            set_mode(&root.path().join(path), 0o755);
        }
        (root, nix::unistd::getuid().as_raw())
    }

    fn set_mode(path: &Path, mode: u32) {
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
    }

    fn opens(root: &Path, prefix: &str, owner: Option<u32>) -> bool {
        open_prefix(root, Path::new(prefix), owner).is_some()
    }

    #[test]
    fn the_prefix_of_a_container_is_trusted_when_only_the_owner_can_change_it() {
        let (root, owner) = container();
        for prefix in ["/", "/host", "/host/", "//host"] {
            assert!(opens(root.path(), prefix, Some(owner)), "{prefix}");
        }
        assert!(!opens(root.path(), "/host", Some(owner + 1)));
        assert!(!opens(root.path(), "/none", Some(owner)));
        // every directory of the path counts, the first and the last too
        for (path, mode) in [("", 0o775), ("host", 0o757), ("host", 0o1777)] {
            set_mode(&root.path().join(path), mode);
            assert!(!opens(root.path(), "/host", Some(owner)), "{path} {mode:o}");
            // a caller with no more rights than the program may name what it likes
            assert!(opens(root.path(), "/host", None), "{path} {mode:o}");
            set_mode(&root.path().join(path), 0o755);
        }
    }

    #[test]
    fn a_trusted_prefix_is_not_reached_by_a_link() {
        let (root, owner) = container();
        symlink("host", root.path().join("link")).unwrap();
        assert!(!opens(root.path(), "/link", Some(owner)));
        assert!(opens(root.path(), "/link", None));
    }

    #[test]
    fn with_more_rights_than_the_caller_a_directory_of_a_user_is_no_prefix() {
        // of the caller, below a directory that everybody can write to
        let dir = tree(&[]);
        assert!(open_prefix(Path::new("/"), dir.path(), Some(0)).is_none());
        assert!(Host::new(dir.path().into(), true).is_none());
    }
}
