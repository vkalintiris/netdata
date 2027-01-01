// SPDX-License-Identifier: GPL-3.0-or-later
//! System calls of macOS, among them those that other systems have and `nix` leaves out here.

use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::io;
use std::mem::{MaybeUninit, size_of, size_of_val};
use std::os::fd::{AsFd, AsRawFd, RawFd};
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use std::ptr;

use nix::errno::Errno;
use nix::unistd::{Gid, Uid};

/// Closes `first` and all descriptors above it. Only right before the command is executed, or when all of them came from
/// the caller: what this program still uses must not be among them.
pub fn close_from(first: RawFd) -> io::Result<()> {
    for fd in open_descriptors()?.into_iter().filter(|fd| *fd >= first) {
        // SAFETY: the call takes an integer. What it closes nobody owns, by the rule above.
        unsafe { libc::close(fd) };
    }
    Ok(())
}

/// The kernel is asked, not `/dev/fd`: that would take one more descriptor, and a `/dev`.
fn open_descriptors() -> io::Result<Vec<RawFd>> {
    let mut room = 128;
    loop {
        let none = libc::proc_fdinfo {
            proc_fd: 0,
            proc_fdtype: 0,
        };
        let mut list = vec![none; room];
        let size = c_int::try_from(size_of_val(list.as_slice())).map_err(io::Error::other)?;
        // SAFETY: the kernel writes at most `size` bytes of these structures of integers to the list.
        let written = unsafe {
            libc::proc_pidinfo(
                libc::getpid(),
                libc::PROC_PIDLISTFDS,
                0,
                list.as_mut_ptr().cast(),
                size,
            )
        };
        let count = match usize::try_from(written) {
            Ok(bytes) if bytes > 0 => bytes / size_of::<libc::proc_fdinfo>(),
            _ => return Err(io::Error::last_os_error()),
        };
        // A full list may be one that was cut.
        if count < room {
            list.truncate(count);
            return Ok(list.into_iter().map(|entry| entry.proc_fd).collect());
        }
        room *= 2;
    }
}

/// Makes `user` the real, effective and saved user: the kernel sets the saved one to the effective one when it is
/// neither of the two in the call. Not `setuid()`, which changes only the effective user of a caller without root.
pub fn set_user(user: Uid) -> nix::Result<()> {
    // SAFETY: the call takes two integers.
    Errno::result(unsafe { libc::setreuid(user.as_raw(), user.as_raw()) }).map(drop)
}

/// Makes `group` the real, effective and saved group, as [`set_user`] does it.
pub fn set_group(group: Gid) -> nix::Result<()> {
    // SAFETY: the call takes two integers.
    Errno::result(unsafe { libc::setregid(group.as_raw(), group.as_raw()) }).map(drop)
}

/// Leaves the process in no group but `group`, and ends the questions of the kernel to the directory service about the
/// groups of the user. An empty list would not do: this kernel takes it for the group of root.
pub fn drop_other_groups(group: Gid) -> nix::Result<()> {
    let only = group.as_raw();
    // SAFETY: the list has the one element that the call is told of, and lives through it.
    Errno::result(unsafe { libc::setgroups(1, &only) }).map(drop)
}

/// The groups that the kernel has for the process, the effective one among them.
pub fn getgroups() -> nix::Result<Vec<Gid>> {
    /// `NGROUPS_MAX`.
    const MOST: c_int = 16;
    let mut groups = [0; MOST as usize];
    // SAFETY: the kernel writes at most as many groups as it is told that there is room for.
    let count = unsafe { libc::getgroups(MOST, groups.as_mut_ptr()) };
    let count = usize::try_from(Errno::result(count)?).map_err(|_| Errno::EINVAL)?;
    Ok(groups.into_iter().take(count).map(Gid::from_raw).collect())
}

/// Gives the process the groups of `user`, and `group`. The kernel holds 16 of them and asks the directory service for
/// the others when a file needs them, so an account may be in more. A list by `setgroups()` would end that.
pub fn initgroups(user: &CStr, group: Gid) -> nix::Result<()> {
    // SAFETY: `user` is a C string that lives through the call. The group is an integer of the same size.
    Errno::result(unsafe { libc::initgroups(user.as_ptr(), group.as_raw().cast_signed()) })
        .map(drop)
}

/// Whether the process has no other real, effective or saved user and group than these.
pub fn has_only(user: Uid, group: Gid) -> nix::Result<bool> {
    let mut info = MaybeUninit::<libc::proc_bsdinfo>::zeroed();
    let size = size_of::<libc::proc_bsdinfo>() as c_int;
    // SAFETY: the kernel writes at most `size` bytes to the structure.
    let written = unsafe {
        libc::proc_pidinfo(
            libc::getpid(),
            libc::PROC_PIDTBSDINFO,
            0,
            info.as_mut_ptr().cast(),
            size,
        )
    };
    if written != size {
        return Err(Errno::last());
    }
    // SAFETY: a structure of integers, for which zero is valid too, and the kernel has filled all of it.
    let info = unsafe { info.assume_init() };
    Ok(
        [info.pbi_ruid, info.pbi_uid, info.pbi_svuid] == [user.as_raw(); 3]
            && [info.pbi_rgid, info.pbi_gid, info.pbi_svgid] == [group.as_raw(); 3],
    )
}

// From sys/acl.h; the libc crate does not have them.
const ACL_TYPE_EXTENDED: c_int = 0x100;
unsafe extern "C" {
    fn acl_get_link_np(path: *const c_char, kind: c_int) -> *mut c_void;
    fn acl_free(object: *mut c_void) -> c_int;
}

/// Whether `path` itself, not what a link points to, has an access control list. What the list says does not count: an
/// empty one and one that only denies are lists too. `path` must exist, a missing one is told as one without a list.
pub fn has_extended_acl(path: &Path) -> io::Result<bool> {
    let path = CString::new(path.as_os_str().as_bytes())?;
    // SAFETY: `path` is a C string that lives through the call. The result is null or a list that acl_free() must
    // release.
    let acl = unsafe { acl_get_link_np(path.as_ptr(), ACL_TYPE_EXTENDED) };
    if acl.is_null() {
        return match Errno::last() {
            Errno::ENOENT => Ok(false),
            error => Err(error.into()),
        };
    }
    // SAFETY: `acl` came from acl_get_link_np() and is not used after this.
    unsafe { acl_free(acl) };
    Ok(true)
}

/// Whether owners and modes on the filesystem of `file` can be believed: it is one of the kernel's own for disks, root
/// mounted it, and it is not told to ignore the owners. A user can mount images of disks, and filesystems that a program
/// of that user answers for, under any name.
pub fn is_filesystem_of_root(file: impl AsFd) -> nix::Result<bool> {
    let mut status = MaybeUninit::<libc::statfs>::zeroed();
    // SAFETY: the descriptor is open, and the kernel writes the one structure.
    Errno::result(unsafe { libc::fstatfs(file.as_fd().as_raw_fd(), status.as_mut_ptr()) })?;
    // SAFETY: a structure of integers, for which zero is valid too, and the call has filled it.
    let status = unsafe { status.assume_init() };
    // SAFETY: the kernel ends the name with a zero byte, and the structure lives on.
    let kind = unsafe { CStr::from_ptr(ptr::from_ref(&status.f_fstypename).cast()) };
    Ok(matches!(kind.to_bytes(), b"apfs" | b"hfs")
        && status.f_owner == 0
        && status.f_flags & libc::MNT_IGNORE_OWNERSHIP as u32 == 0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use nix::unistd::{getegid, geteuid, getgid, getuid};
    use std::fs::{self, File};
    use std::process::Command;

    #[test]
    fn open_descriptors_are_found_however_many() {
        let files: Vec<File> = (0..200)
            .map(|_| File::open("/dev/null").expect("a descriptor"))
            .collect();
        let found = open_descriptors().expect("a list");
        assert!(files.iter().all(|file| found.contains(&file.as_raw_fd())));
    }

    #[test]
    fn the_identity_is_that_of_the_process() {
        let (user, group) = (getuid(), getgid());
        assert_eq!((user, group), (geteuid(), getegid()));
        assert_eq!(has_only(user, group), Ok(true));
        assert_eq!(has_only(Uid::from_raw(user.as_raw() + 1), group), Ok(false));
        assert_eq!(has_only(user, Gid::from_raw(group.as_raw() + 1)), Ok(false));
        assert!(getgroups().expect("groups").contains(&group));
    }

    #[test]
    fn without_root_only_the_own_identity_can_be_set() {
        let (user, group) = (getuid(), getgid());
        if user.is_root() {
            return;
        }
        assert_eq!(set_group(group), Ok(()));
        assert_eq!(set_user(user), Ok(()));
        assert_eq!(set_user(Uid::from_raw(0)), Err(Errno::EPERM));
        assert_eq!(set_group(Gid::from_raw(0)), Err(Errno::EPERM));
        assert_eq!(drop_other_groups(group), Err(Errno::EPERM));
        assert_eq!(initgroups(c"nobody", group), Err(Errno::EPERM));
    }

    #[test]
    fn any_access_control_list_is_seen() {
        let directory = std::env::temp_dir().join(format!("exec-helpers.{}", std::process::id()));
        fs::create_dir(&directory).expect("a directory");
        let link = directory.join("link");
        std::os::unix::fs::symlink(&directory, &link).expect("a link");
        let chmod = |arguments: &[&str]| {
            let mut command = Command::new("/bin/chmod");
            let status = command.args(arguments).arg(&directory).status();
            assert!(status.expect("chmod runs").success());
        };
        let before = has_extended_acl(&directory).expect("an answer");
        chmod(&["+a", "everyone deny delete"]);
        let with = has_extended_acl(&directory).expect("an answer");
        let of_link = has_extended_acl(&link).expect("an answer");
        chmod(&["-N"]);
        let after = has_extended_acl(&directory).expect("an answer");
        fs::remove_dir_all(&directory).expect("removed");
        assert_eq!([before, with, of_link, after], [false, true, false, false]);
    }

    #[test]
    fn filesystems_that_are_no_disks_of_root_are_told_apart() {
        let of_root = |path| is_filesystem_of_root(File::open(path).expect("a file"));
        assert_eq!(of_root("/usr/bin"), Ok(true));
        assert_eq!(of_root("/dev/null"), Ok(false));
    }
}
