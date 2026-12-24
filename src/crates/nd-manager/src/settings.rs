// SPDX-License-Identifier: GPL-3.0-or-later

//! Makes sure that the Agent can read its settings.
//!
//! Earlier Agents read `netdata.conf` and `stream.conf` as root, before they became another user. This one is never root,
//! and goes on with its defaults if it cannot read them: then the dashboard listens on all addresses. The other files are
//! read by the user of the Agent in both. `cloud.conf` is in the state, where [`crate::state`] takes care of it.
//!
//! Without root, the earlier ones ignored such files too, so there a warning is enough.

use crate::as_user;
use crate::files;
use crate::launcher::Account;
use crate::log;
use crate::migrate::netdata_conf;
use crate::setup::{is_root, state_directory};
use crate::state::{c_string, open_at, open_directory, open_private};
use crate::sys::check;
use std::collections::BTreeMap;
use std::fs::{File, Permissions};
use std::io;
use std::os::fd::AsRawFd;
use std::os::unix::fs::{MetadataExt, PermissionsExt, fchown};
use std::path::{Path, PathBuf};

/// Where the Agent looks for its settings if nothing names another place. It is a part of the program.
const DIRECTORY: &str = "/etc/netdata";
/// The options of the Agent that take a value: see `option_definitions` in `src/daemon/main.c`.
const WITH_VALUE: &str = "cPipstuW";
/// The options for the directories of the Agent, with the variables that name the usual ones. Each has two names.
const DIRECTORIES: [(&str, &str, &str); 3] = [
    ("NETDATA_CACHE_DIR", "cache", "cache directory"),
    ("NETDATA_LIB_DIR", "lib", "lib directory"),
    ("NETDATA_LOG_DIR", "log", "log directory"),
];
/// Larger than any configuration.
const MAX_SIZE: u64 = 4 << 20;

/// To be called before each start of an Agent with these arguments. An error is why it must not start, and only root gets
/// one for what the Agent cannot read.
pub fn settle(args: &[String], account: &Account) -> Result<(), String> {
    let named = PathBuf::from(state_directory("NETDATA_USER_CONFIG_DIR"));
    let own = own_file(args, &named);
    let settings = Settings {
        account,
        directories: [DIRECTORY.into(), named],
    };
    settings.settle(own)
}

/// The file that takes the place of `netdata.conf`. The Agent starts in the directory that the service names.
fn own_file(args: &[String], named: &Path) -> Option<PathBuf> {
    option(args, 'c').map(|file| named.join(file))
}

/// The directories that `netdata.conf` names for an Agent with these arguments, by the variables of the usual ones. They
/// are made for the user of the Agent and given to it, so only what nobody but root can have written there counts.
pub fn directories(args: &[String], account: &Account) -> BTreeMap<String, String> {
    let own = own_file(args, Path::new(&state_directory("NETDATA_USER_CONFIG_DIR")));
    let path = own.unwrap_or_else(|| Path::new(DIRECTORY).join("netdata.conf"));
    let trusted = files::trusted(&path).and_then(|path| files::read(&path));
    let text = match &trusted {
        Ok(text) => text.clone().unwrap_or_default(),
        // Only to name them.
        Err(_) => files::read(&path).ok().flatten().unwrap_or_default(),
    };
    let named = DIRECTORIES
        .iter()
        .filter_map(|(variable, name, former_name)| {
            let value = netdata_conf::value(&text, "directories", name)
                .or_else(|| netdata_conf::value(&text, "global", former_name))?;
            let is_new = value.starts_with('/') && value != state_directory(variable);
            is_new.then(|| (variable.to_string(), value))
        });
    let named: BTreeMap<_, _> = named.collect();
    let Err(reason) = trusted else {
        return named;
    };
    for directory in named.values() {
        let is_right = |meta: std::fs::Metadata| meta.uid() == account.uid;
        if is_root() && !std::fs::metadata(directory).is_ok_and(is_right) {
            log(&format!(
                "nd-manager does not give '{directory}' to the user of the Agent, because of who can change the file that names it: {reason}"
            ));
        }
    }
    BTreeMap::new()
}

/// The same for an Agent that will get its settings from this directory, or a copy of it.
pub fn settle_in(directory: &Path, args: &[String], account: &Account) -> Result<(), String> {
    let settings = Settings {
        account,
        directories: [directory.into(), directory.into()],
    };
    settings.settle(own_file(args, directory))
}

/// Whether the sandbox of the service, or the system, lets nobody change the settings.
pub fn are_read_only() -> bool {
    // SAFETY: the path is a valid string.
    let access = check(unsafe { libc::access(c"/etc/netdata".as_ptr(), libc::W_OK) });
    access.is_err_and(|e| e.raw_os_error() == Some(libc::EROFS))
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
        let text = |e: io::Error| match e.raw_os_error() {
            // Before each start, the unit does this outside of the sandbox. Earlier versions ignore that line.
            Some(libc::EROFS) => format!(
                "nd-manager cannot change it: {e}. If that is only so for the service, its next start does it, with systemd 231 or later"
            ),
            _ => format!("nd-manager cannot change it: {e}"),
        };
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
        as_user::read(&name, user, MAX_SIZE)
            .map_err(|e| format!("cannot find out whether the Agent can read its settings: {e}"))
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
