// SPDX-License-Identifier: GPL-3.0-or-later

//! Gives the Agent the directories it writes to. It cannot create them or take them over itself, because it never runs
//! as root.

use crate::launcher::Account;
use crate::owners;
use crate::setup::state_directory;
use crate::sys::check;
use std::collections::BTreeMap;
use std::ffi::{CStr, CString, OsStr};
use std::fs::{self, File, Permissions};
use std::io;
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{MetadataExt, PermissionsExt, fchown};
use std::path::{Component, Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

struct Directory {
    /// Names the variable that has the path.
    variable: &'static str,
    /// Of a new one. The same as in tmpfiles.conf.
    mode: libc::mode_t,
}

const DIRECTORIES: [Directory; 4] = [
    Directory {
        variable: "NETDATA_CACHE_DIR",
        mode: 0o755,
    },
    Directory {
        variable: "NETDATA_LIB_DIR",
        mode: 0o770,
    },
    Directory {
        variable: "NETDATA_LOG_DIR",
        mode: 0o755,
    },
    // The service manager creates it, for root and the group of the Agent.
    Directory {
        variable: "NETDATA_RUN_DIR",
        mode: 0o755,
    },
];

/// Makes the directories that are missing, and gives all of them to the user of the Agent. To be called before each start of
/// an Agent. Never fails: the Agent says what it cannot work without.
pub fn prepare(env: &BTreeMap<String, String>, account: &Account) {
    for directory in &DIRECTORIES {
        let Some(path) = env.get(directory.variable) else {
            continue;
        };
        match make(Path::new(path), directory, account) {
            Ok(true) => crate::log(&format!("made '{path}' for the user of the Agent")),
            Ok(false) => {}
            Err(e) => crate::log(&format!("cannot make '{path}': {e}")),
        }
    }
    owners::settle(env, account);
}

/// Returns whether there was something to do.
fn make(path: &Path, directory: &Directory, account: &Account) -> Result<bool, String> {
    // This follows links, but only to learn that nothing has to be done.
    match fs::metadata(path) {
        Ok(_) => return Ok(false),
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(e.to_string()),
    }
    let (Some(parent), Some(name)) = (path.parent(), path.file_name()) else {
        return Err("it is not a path of a directory".into());
    };
    let parent = open_trusted(parent)?;
    let name = c_string(name)?;
    // SAFETY: the name is a valid string.
    check(unsafe { libc::mkdirat(parent.as_raw_fd(), name.as_ptr(), 0o700) })
        .map_err(|e| e.to_string())?;
    let opened = open_directory(Some(&parent), &name, libc::O_RDONLY)?;
    opened
        .set_permissions(Permissions::from_mode(directory.mode))
        .map_err(|e| e.to_string())?;
    fchown(&opened, Some(account.uid), Some(account.gid)).map_err(|e| e.to_string())?;
    Ok(true)
}

/// Names the directories that this process cannot write to, for an Agent that runs as the same user.
pub fn check_access(env: &BTreeMap<String, String>) {
    for path in DIRECTORIES.iter().filter_map(|d| env.get(d.variable)) {
        let writable = c_string(OsStr::new(path)).is_ok_and(|path| {
            // SAFETY: the path is a valid string.
            unsafe { libc::access(path.as_ptr(), libc::W_OK | libc::X_OK) == 0 }
        });
        if !writable {
            crate::log(&format!(
                "the user of the Agent cannot write to '{path}': make it the owner, or let its group write there"
            ));
        }
    }
}

/// The directories whose content may belong to root, because earlier versions had plugins that ran as root.
const TAKEN_OVER: [&str; 4] = [
    "NETDATA_CACHE_DIR",
    "NETDATA_LIB_DIR",
    "NETDATA_LOG_DIR",
    "NETDATA_RUN_DIR",
];

/// Deeper than anything the Agent or its plugins make.
const MAX_DEPTH: usize = 64;

/// The kernel notes times of changes that are older than the clock by less than this.
const TICK: Duration = Duration::from_millis(20);

/// Gives the files of root in the directories of the Agent to its user, who can change these directories, maybe at this
/// very moment. So every file is opened first, without following a link, and only what is open is looked at and changed.
/// If the Agent ran as the user `former` until now, that one's files go along.
pub fn take_over_files(account: &Account, former: Option<libc::uid_t>) {
    let former = former.unwrap_or(0);
    for path in TAKEN_OVER.map(state_directory) {
        if let Err(e) = take_over(Path::new(&path), account, former) {
            crate::log(&format!("cannot take over the files in '{path}': {e}"));
        }
    }
}

/// The same for what is in one directory, which is open.
pub fn take_over_content(directory: &File, path: &Path, account: &Account, former: libc::uid_t) {
    let shown = path.display();
    let mount = match mount_of(directory) {
        Ok(mount) => mount,
        Err(e) => {
            crate::log(&format!("cannot take over the files in '{shown}': {e}"));
            return;
        }
    };
    let began = now();
    std::thread::sleep(TICK);
    let mut taken = Taken::default();
    let mut walk = Walk {
        account,
        former,
        mount,
        began,
        taken: &mut taken,
    };
    let result = walk.directory(directory, path, 0);
    if taken.given > 0 {
        crate::log(&format!(
            "gave {} files and directories in '{shown}' to the user of the Agent",
            taken.given
        ));
    }
    if let Err(e) = result {
        crate::log(&format!("cannot take over the files in '{shown}': {e}"));
    }
    if let Some((first, reason)) = taken.first_left {
        crate::log(&format!(
            "left {} files or directories in '{shown}' as they are. The first is {first:?}: {reason}",
            taken.left
        ));
    }
}

#[derive(Default)]
struct Taken {
    given: usize,
    left: usize,
    first_left: Option<(PathBuf, String)>,
}

fn take_over(path: &Path, account: &Account, former: libc::uid_t) -> Result<(), String> {
    let (Some(parent), Some(name)) = (path.parent(), path.file_name()) else {
        return Err("it is not a path of a directory".into());
    };
    if !fs::exists(path).map_err(|e| e.to_string())? {
        return Ok(());
    }
    let parent = open_trusted(parent)?;
    let directory = open_directory(Some(&parent), &c_string(name)?, libc::O_RDONLY)?;
    let owner = directory.metadata().map_err(|e| e.to_string())?.uid();
    if is_former(owner, former, account) {
        change_owner(&directory, account)?;
        crate::log(&format!(
            "gave '{}' to the user of the Agent",
            path.display()
        ));
    }
    take_over_content(&directory, path, account, former);
    Ok(())
}

fn is_former(owner: libc::uid_t, former: libc::uid_t, account: &Account) -> bool {
    (owner == 0 || owner == former) && owner != account.uid
}

/// The group stays: that of root lets containers in that run as another user. The kernel takes setuid bits and
/// capabilities away from a file.
fn change_owner(file: &File, account: &Account) -> Result<(), String> {
    // SAFETY: the descriptor is open, and the name is an empty string.
    check(unsafe {
        libc::fchownat(
            file.as_raw_fd(),
            c"".as_ptr(),
            account.uid,
            libc::gid_t::MAX,
            libc::AT_EMPTY_PATH,
        )
    })
    .map_err(|e| e.to_string())?;
    Ok(())
}

struct Walk<'a> {
    account: &'a Account,
    former: libc::uid_t,
    /// Where the walk began. A file system that is mounted below, even a part of the same one, belongs to somebody else.
    mount: u64,
    /// The time before it, in seconds and nanoseconds.
    began: (i64, i64),
    taken: &'a mut Taken,
}

impl Walk<'_> {
    fn is_former(&self, owner: libc::uid_t) -> bool {
        is_former(owner, self.former, self.account)
    }

    fn give(&mut self, file: &File) -> Result<(), String> {
        change_owner(file, self.account)?;
        self.taken.given += 1;
        Ok(())
    }

    /// An error if the open file has another name than this one, or had one a moment ago.
    ///
    /// If the name here goes, only the other one is left, and the kernel counts one name while it still finds the one here.
    /// So nobody may have made or removed one since before the walk, which the file remembers as the time of a change.
    fn has_only(&self, directory: &File, name: &CStr, file: &File) -> Result<(), String> {
        let text = |e: io::Error| e.to_string();
        let named = stat_at(directory, name).map_err(text)?;
        if named.st_nlink != 1 {
            return Err("it has more than one name".into());
        }
        let meta = file.metadata().map_err(text)?;
        let is_same = (named.st_dev, named.st_ino) == (meta.dev() as _, meta.ino() as _);
        let changed = (meta.ctime(), meta.ctime_nsec());
        // Later than now is a clock that was wrong, or is.
        if !is_same || (changed > self.began && changed <= now()) {
            return Err("somebody changes it at this moment".into());
        }
        Ok(())
    }

    fn directory(&mut self, directory: &File, path: &Path, depth: usize) -> io::Result<()> {
        // The link leads to the open directory, whatever its name is now.
        for entry in fs::read_dir(format!("/proc/self/fd/{}", directory.as_raw_fd()))? {
            let name = entry?.file_name();
            let path = path.join(&name);
            if let Err(reason) = self.entry(directory, &name, &path, depth) {
                self.taken.left += 1;
                self.taken.first_left.get_or_insert((path, reason));
            }
        }
        Ok(())
    }

    /// An error is why something stays as it is.
    fn entry(
        &mut self,
        directory: &File,
        name: &OsStr,
        path: &Path,
        depth: usize,
    ) -> Result<(), String> {
        let text = |e: io::Error| e.to_string();
        // This opens neither a device nor a pipe, and gets a link itself.
        let flags = libc::O_PATH | libc::O_NOFOLLOW | libc::O_CLOEXEC;
        let file = match open_at(directory, &c_string(name)?, flags) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
            other => other.map_err(text)?,
        };
        let meta = file.metadata().map_err(text)?;
        let is_former = self.is_former(meta.uid());
        if !meta.is_dir() && !(meta.is_file() && is_former) {
            return Ok(());
        }
        if mount_of(&file).map_err(text)? != self.mount {
            return if is_former {
                Err("it is on another file system".into())
            } else {
                Ok(())
            };
        }
        // Another name can be one outside of the directory, for a file that the Agent must not get.
        if meta.is_file() {
            self.has_only(directory, &c_string(name)?, &file)?;
        }
        if is_former {
            self.give(&file)?;
        }
        if meta.is_dir() {
            if depth == MAX_DEPTH {
                return Err("it is too deep".into());
            }
            let flags = libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC;
            let opened = open_at(&file, c".", flags).map_err(text)?;
            self.directory(&opened, path, depth + 1).map_err(text)?;
        }
        Ok(())
    }
}

pub fn open_at(directory: &File, name: &CStr, flags: libc::c_int) -> io::Result<File> {
    // SAFETY: the name is a valid string, and the new descriptor is owned by nobody else.
    check(unsafe { libc::openat(directory.as_raw_fd(), name.as_ptr(), flags) })
        .map(|fd| unsafe { File::from_raw_fd(fd) })
}

fn now() -> (i64, i64) {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    (now.as_secs() as i64, now.subsec_nanos().into())
}

/// Does not follow a link.
fn stat_at(directory: &File, name: &CStr) -> io::Result<libc::stat> {
    let mut found = std::mem::MaybeUninit::uninit();
    let flags = libc::AT_SYMLINK_NOFOLLOW;
    // SAFETY: the name is a valid string, and the structure is filled if there is no error.
    unsafe {
        let directory = directory.as_raw_fd();
        check(libc::fstatat(
            directory,
            name.as_ptr(),
            found.as_mut_ptr(),
            flags,
        ))?;
        Ok(found.assume_init())
    }
}

/// The number of the mount that a file was opened through. Unlike that of the device, it tells a directory apart that is
/// mounted from the same file system.
fn mount_of(file: &File) -> io::Result<u64> {
    let info = fs::read_to_string(format!("/proc/self/fdinfo/{}", file.as_raw_fd()))?;
    let mut lines = info.lines();
    lines
        .find_map(|line| line.strip_prefix("mnt_id:")?.trim().parse().ok())
        .ok_or_else(|| io::Error::other("the kernel does not tell which file system it is on"))
}

/// Opens a directory that only root can change, and to which only such directories lead. Whoever could change one of
/// them could have a directory of their choice given to the account.
pub fn open_trusted(path: &Path) -> Result<File, String> {
    match open_private(path)? {
        (directory, 0) => Ok(directory),
        _ => Err("users other than root can change a directory above it".into()),
    }
}

/// Opens a directory that only root and one other user can change, and says who that is: 0 if it is only root. Below the
/// first directory of that user, all belong to them, because they could have put one of root there.
pub fn open_private(path: &Path) -> Result<(File, u32), String> {
    let mut parts = path.components();
    if parts.next() != Some(Component::RootDir) {
        return Err("the path is not absolute".into());
    }
    let mut directory = open_directory(None, c"/", libc::O_PATH)?;
    let mut owner = 0;
    loop {
        let meta = directory.metadata().map_err(|e| e.to_string())?;
        if owner == 0 {
            owner = meta.uid();
        }
        if meta.uid() != owner || meta.mode() & 0o022 != 0 {
            return Err(
                "users other than root, or than its owner, can change a directory above it".into(),
            );
        }
        directory = match parts.next() {
            None => return Ok((directory, owner)),
            Some(Component::Normal(name)) => {
                open_directory(Some(&directory), &c_string(name)?, libc::O_PATH)?
            }
            Some(_) => return Err("the path has '..' in it".into()),
        };
    }
}

pub fn open_directory(
    parent: Option<&File>,
    name: &CStr,
    how: libc::c_int,
) -> Result<File, String> {
    let parent = parent.map_or(libc::AT_FDCWD, |p| p.as_raw_fd());
    let flags = how | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC;
    // SAFETY: the name is a valid string, and the new descriptor is owned by nobody else.
    let opened = check(unsafe { libc::openat(parent, name.as_ptr(), flags) })
        .map(|fd| unsafe { File::from_raw_fd(fd) });
    opened.map_err(|e| match e.raw_os_error() {
        Some(libc::ENOTDIR | libc::ELOOP) => {
            format!("'{}' is a link, or no directory", name.to_string_lossy())
        }
        _ => format!("'{}': {e}", name.to_string_lossy()),
    })
}

pub fn c_string(name: &OsStr) -> Result<CString, String> {
    CString::new(name.as_bytes()).map_err(|e| e.to_string())
}
