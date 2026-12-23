// SPDX-License-Identifier: GPL-3.0-or-later

//! Makes sure that the Agent can read its settings.
//!
//! Earlier Agents read `netdata.conf` and `stream.conf` as root, before they became another user. This one is never root,
//! and goes on with its defaults if it cannot read them: then the dashboard listens on all addresses. The other files are
//! read by the user of the Agent in both. `cloud.conf` is in the state, where [`crate::state`] takes care of it.
//!
//! Without root, the earlier ones ignored such files too, so there a warning is enough.

use crate::launcher::Account;
use crate::log;
use crate::migrate::netdata_conf;
use crate::setup::{is_root, state_directory};
use crate::spawn::set_groups;
use crate::state::{c_string, open_at, open_directory, open_private};
use crate::sys::{check, retry};
use std::ffi::CStr;
use std::fs::{File, Permissions};
use std::io::{self, Read};
use std::os::fd::{AsRawFd, RawFd};
use std::os::unix::fs::{MetadataExt, PermissionsExt, fchown};
use std::path::{Path, PathBuf};

/// Where the Agent looks for its settings if nothing names another place. It is a part of the program.
const DIRECTORY: &str = "/etc/netdata";
/// The options of the Agent that take a value: see `option_definitions` in `src/daemon/main.c`.
const WITH_VALUE: &str = "cPipstuW";
/// Larger than any configuration.
const MAX_SIZE: u64 = 4 << 20;

/// To be called before each start of an Agent with these arguments. An error is why it must not start, and only root gets
/// one for what the Agent cannot read.
pub fn settle(args: &[String], account: &Account) -> Result<(), String> {
    let named = PathBuf::from(state_directory("NETDATA_USER_CONFIG_DIR"));
    // The Agent starts in the directory that the service names.
    let own = option(args, 'c').map(|file| named.join(file));
    let settings = Settings {
        account,
        directories: [DIRECTORY.into(), named],
    };
    settings.settle(own)
}

/// The same for an Agent that will get its settings from this directory, or a copy of it.
pub fn settle_in(directory: &Path, account: &Account) -> Result<(), String> {
    let settings = Settings {
        account,
        directories: [directory.into(), directory.into()],
    };
    settings.settle(None)
}

/// The value of an option, as getopt() finds it.
fn option(args: &[String], wanted: char) -> Option<&str> {
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        if arg == "--" {
            break;
        }
        let Some(letters) = arg.strip_prefix('-') else {
            continue;
        };
        for (at, letter) in letters.char_indices() {
            if WITH_VALUE.contains(letter) {
                let rest = &letters[at + letter.len_utf8()..];
                let value = Some(rest).filter(|rest| !rest.is_empty());
                let value = value.or_else(|| args.next().map(String::as_str));
                if letter == wanted {
                    return value;
                }
                break;
            }
        }
    }
    None
}

struct Settings<'a> {
    account: &'a Account,
    /// Those of the configuration, as the Agent and the administrator name them.
    directories: [PathBuf; 2],
}

impl Settings<'_> {
    /// `own` is a file that takes the place of `netdata.conf`.
    fn settle(&self, own: Option<PathBuf>) -> Result<(), String> {
        let usual = &self.directories[0];
        let text = self.read(&own.unwrap_or_else(|| usual.join("netdata.conf")), true)?;
        let named = [("directories", "config"), ("global", "config directory")];
        let mut named = named.iter();
        let named = named.find_map(|(section, name)| netdata_conf::value(&text, section, name));
        let directory = named.map_or_else(|| usual.clone(), PathBuf::from);
        // The user of the Agent may be the one who wrote what the file says.
        let is_known = self.directories.contains(&directory);
        self.read(&directory.join("stream.conf"), is_known)?;
        Ok(())
    }

    /// What the Agent will find in a file, which is nothing if it is not there.
    fn read(&self, path: &Path, may_change: bool) -> Result<Vec<u8>, String> {
        let mut found = self.look(path)?;
        let mut reason = "a directory above it, or the system, keeps this user out".to_owned();
        if is_denied(&found) {
            match self.allow(path, may_change) {
                Ok(()) => found = self.look(path)?,
                Err(e) => reason = e,
            }
        }
        if !is_denied(&found) {
            // Whatever else is wrong with it, root could not have read it either.
            return Ok(found.unwrap_or_default());
        }
        let (Account { uid, gid, .. }, path) = (self.account, path.display());
        let effect = if is_root() {
            "The Agent does not start, because it would ignore the settings in it, and its dashboard could be open to everybody"
        } else {
            "The Agent ignores the settings in it, and its dashboard may be open to everybody"
        };
        let message = format!(
            "the user of the Agent, with the number {uid}, cannot read '{path}': {reason}. {effect}. Let this user enter the directory and read the file. For example: chgrp {gid} '{path}' && chmod g+r '{path}'"
        );
        if is_root() {
            return Err(message);
        }
        log(&message);
        Ok(Vec::new())
    }

    /// Lets the group of the Agent read a file, and enter the directory of the configuration. Both can belong to another
    /// user than root, as in a container with a directory of the host.
    fn allow(&self, path: &Path, may_change: bool) -> Result<(), String> {
        if !is_root() {
            return Err("nd-manager is not root, and cannot change that".into());
        }
        if !may_change {
            return Err(
                "only 'netdata.conf' names its directory, and nd-manager changes nothing there"
                    .into(),
            );
        }
        let (Some(parent), Some(name)) = (path.parent(), path.file_name()) else {
            return Err("it is not a path of a file".into());
        };
        // Only root and this user can put anything there. So what has the name is what one of them wants to have it.
        let (directory, owner) = open_private(parent)?;
        // Another one, such as the home directory of root, can have more in it than settings.
        if self.directories.iter().any(|known| known == parent) {
            let opened = open_directory(Some(&directory), c".", libc::O_RDONLY)?;
            self.change(&opened, parent, 0o1, 0o5)?;
            if !is_denied(&self.look(path)?) {
                return Ok(());
            }
        }
        let flags = libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_NOCTTY;
        let file = open_at(&directory, &c_string(name)?, flags | libc::O_CLOEXEC);
        let file = file.map_err(|e| match e.raw_os_error() {
            Some(libc::ELOOP) => "it is a link, and nd-manager does not follow it".into(),
            _ => e.to_string(),
        })?;
        // That user could have moved a file of somebody else there, to have the Agent read it.
        let uid = file.metadata().map_err(|e| e.to_string())?.uid();
        if owner != 0 && uid != owner {
            return Err(format!(
                "it belongs to the user with the number {uid}, but the one with the number {owner} can change a directory above it"
            ));
        }
        self.change(&file, path, 0o4, 0o4)
    }

    /// Gives the group of the Agent the bits in `gives`, if the user of the Agent lacks one of those in `needs`.
    fn change(&self, file: &File, path: &Path, needs: u32, gives: u32) -> Result<(), String> {
        let text = |e: io::Error| format!("nd-manager cannot change it: {e}");
        let meta = file.metadata().map_err(text)?;
        let own = self.account.gid;
        let (gid, mode) = (meta.gid(), meta.mode() & 0o7777);
        let is_member = gid == own || self.account.groups.contains(&gid);
        let has = if is_member { mode >> 3 } else { mode };
        if has & needs == needs {
            return Ok(());
        }
        if !meta.is_dir() && !(meta.is_file() && meta.nlink() == 1) {
            return Err("it has more than one name, or is no file".into());
        }
        // There, the bits of the group are the limit of all entries, and more of them could let others in.
        if has_access_list(file).map_err(text)? {
            return Err("it has an access list, which nd-manager does not change".into());
        }
        // That of root has nobody else in it.
        if gid != own && gid != 0 && mode & 0o070 != 0 {
            return Err(format!(
                "the group with the number {gid} has access to it, and would lose that: add the user to this group, or decide who needs the file"
            ));
        }
        let keeps = if gid == own { mode } else { mode & !0o070 };
        let wanted = keeps | gives << 3;
        let set = |mode| file.set_permissions(Permissions::from_mode(mode));
        if gid != own {
            // The new group must not have for a moment what the old one had.
            if keeps != mode {
                set(keeps).map_err(text)?;
            }
            fchown(file, None, Some(own)).map_err(text)?;
        }
        set(wanted).map_err(text)?;
        log(&format!(
            "the user of the Agent could not read '{}': it has the group {own} and the mode {wanted:04o} now",
            path.display()
        ));
        Ok(())
    }

    /// Reads a file as the user of the Agent, because only the kernel knows what that one may do. The outer error means
    /// that this was not possible.
    fn look(&self, path: &Path) -> Result<io::Result<Vec<u8>>, String> {
        let name = c_string(path.as_os_str())?;
        let user = is_root().then_some(self.account);
        let answer = ask(&name, user)
            .map_err(|e| format!("cannot find out whether the Agent can read its settings: {e}"))?;
        let (errno, text) = answer
            .split_first_chunk()
            .ok_or("the process that reads the settings of the Agent ended")?;
        Ok(match i32::from_ne_bytes(*errno) {
            0 => Ok(text.to_vec()),
            NOT_THE_USER => {
                return Err("nd-manager cannot read the settings as the user of the Agent".into());
            }
            errno => Err(io::Error::from_raw_os_error(errno)),
        })
    }
}

fn is_denied<T>(result: &io::Result<T>) -> bool {
    let error = result.as_ref().err().and_then(io::Error::raw_os_error);
    matches!(error, Some(libc::EACCES | libc::EPERM))
}

fn has_access_list(file: &File) -> io::Result<bool> {
    let name = c"system.posix_acl_access";
    // SAFETY: the name is a valid string, and nothing is written for a size of 0.
    let size = unsafe { libc::fgetxattr(file.as_raw_fd(), name.as_ptr(), std::ptr::null_mut(), 0) };
    if size >= 0 {
        return Ok(size > 0);
    }
    let e = io::Error::last_os_error();
    match e.raw_os_error() {
        Some(libc::ENODATA | libc::EOPNOTSUPP) => Ok(false),
        _ => Err(e),
    }
}

/// In place of an error number.
const NOT_THE_USER: i32 = -1;

/// Has a process of its own read a file, as `user` if there is one. The answer is an error number and the text.
fn ask(name: &CStr, user: Option<&Account>) -> io::Result<Vec<u8>> {
    let (reader, writer) = io::pipe()?;
    // SAFETY: the child makes only plain system calls on memory from before the fork, and does not return.
    let pid = unsafe {
        let pid = check(libc::fork())?;
        if pid == 0 {
            // Otherwise it would never learn that nobody reads any more.
            libc::close(reader.as_raw_fd());
            answer(name, user, writer.as_raw_fd());
        }
        pid
    };
    drop(writer);
    let mut answer = Vec::new();
    // The child ends after this, because there is no reader any more.
    let result = reader.take(MAX_SIZE).read_to_end(&mut answer);
    // SAFETY: the status is not asked for. It fails if this process ignores SIGCHLD, and then nothing is left to do.
    let _ = retry(|| check(unsafe { libc::waitpid(pid, std::ptr::null_mut(), 0) }));
    result.map(|_| answer)
}

/// Runs in the child.
unsafe fn answer(name: &CStr, user: Option<&Account>, out: RawFd) -> ! {
    let flags = libc::O_RDONLY | libc::O_NONBLOCK | libc::O_NOCTTY | libc::O_CLOEXEC;
    let mut text = [0u8; 4096];
    unsafe {
        let is_user = user.is_none_or(|user| look_as(user));
        let file = if is_user {
            libc::open(name.as_ptr(), flags)
        } else {
            -1
        };
        let mut size = match file {
            -1 => -1,
            _ => libc::read(file, text.as_mut_ptr().cast(), text.len()),
        };
        let errno = match size {
            _ if !is_user => NOT_THE_USER,
            -1 => *libc::__errno_location(),
            _ => 0,
        };
        libc::write(out, (&raw const errno).cast(), size_of::<i32>());
        while size > 0 && libc::write(out, text.as_ptr().cast(), size as usize) == size {
            size = libc::read(file, text.as_mut_ptr().cast(), text.len());
        }
        libc::_exit(0)
    }
}

/// Opens files as another user from now on. The process still belongs to root, so other processes of that user can neither
/// stop it nor look into it.
unsafe fn look_as(user: &Account) -> bool {
    unsafe {
        // Without root's number here, the kernel also takes away the capabilities that go beyond the bits of a file.
        set_groups(&user.groups) && {
            libc::setfsgid(user.gid);
            libc::setfsuid(user.uid);
            // They return the number from before, also after an error.
            libc::setfsgid(libc::gid_t::MAX) as libc::gid_t == user.gid
                && libc::setfsuid(libc::uid_t::MAX) as libc::uid_t == user.uid
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_file_of_the_arguments_is_found() {
        for (line, expected) in [
            ("", None),
            ("-D -s /host -p 19999", None),
            ("-D -c /a", Some("/a")),
            ("-Dc /a", Some("/a")),
            ("-c/a -D", Some("/a")),
            ("-p -c -c /a", Some("/a")),
            ("-p-c /a", None),
            ("-- -c /a", None),
            ("-W set web -c /a", Some("/a")),
            ("-D -c", None),
        ] {
            let args: Vec<String> = line.split_whitespace().map(String::from).collect();
            assert_eq!(option(&args, 'c'), expected, "{line}");
        }
    }
}
