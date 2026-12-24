// SPDX-License-Identifier: GPL-3.0-or-later

//! The directories of the Agent belong to the user that the configuration names, whoever had them before. When one gets
//! another owner, the files in it that belong to the former one go along. The other files do at each start, whoever has
//! them, but not in the directories below that of the logs or the state, which may be there for somebody else.
//!
//! Nobody else decides this: `tmpfiles.d` of the package names only `/run/netdata`, because at every start of the system it
//! would take the others away from a user with another name than `netdata`.

use crate::accounts;
use crate::as_user;
use crate::launcher::Account;
use crate::log;
use crate::setup::is_root;
use crate::state::{Given, open_directory, open_own, take_over_content};
use crate::sys::check;
use std::collections::BTreeMap;
use std::ffi::CStr;
use std::fs::{File, Permissions};
use std::io;
use std::os::fd::AsRawFd;
use std::os::unix::fs::{MetadataExt, PermissionsExt, fchown};
use std::path::Path;

/// The variables that name them.
const DIRECTORIES: [&str; 3] = [CACHE, LIB, "NETDATA_LOG_DIR"];
const CACHE: &str = "NETDATA_CACHE_DIR";
const LIB: &str = "NETDATA_LIB_DIR";
/// The service manager makes it for `netdata`.
const RUN: &str = "NETDATA_RUN_DIR";
/// In [`LIB`]. An Agent that cannot open them does not start.
const INNER: [&CStr; 2] = [c"registry", c"cloud.d"];

/// For [`crate::state::prepare`], which has made what was missing.
pub fn settle(env: &BTreeMap<String, String>, account: &Account) {
    if !is_root() {
        return;
    }
    let usual = accounts::user(crate::run::USER).ok().flatten();
    let owner = Owner {
        account,
        usual: usual.map(|user| user.uid),
    };
    let is_usual = owner.usual == Some(account.uid);
    let run = (!is_usual).then_some(RUN);
    for variable in DIRECTORIES.into_iter().chain(run) {
        let Some(path) = env.get(variable).map(Path::new) else {
            continue;
        };
        if let Err(e) = owner.settle(path, variable) {
            log(&format!(
                "cannot give '{}' to the user of the Agent: {e}",
                path.display()
            ));
        }
    }
}

struct Owner<'a> {
    account: &'a Account,
    /// `netdata`, who has them unless somebody chose another user.
    usual: Option<libc::uid_t>,
}

impl Owner<'_> {
    fn settle(&self, path: &Path, variable: &str) -> Result<(), String> {
        // This follows links, but only to learn whether an error matters.
        let is_right = |path: &Path| path.metadata().is_ok_and(|m| m.uid() == self.account.uid);
        let directory = match open_own(path, Some(self.account)) {
            Err(_) if is_right(path) => return Ok(()),
            opened => opened?,
        };
        // Earlier Agents did the same at each start, while they were root.
        let given = match variable {
            CACHE => Given::All,
            _ => Given::Files,
        };
        self.give(&directory, path, given)?;
        if variable != LIB {
            return Ok(());
        }
        // The user of the Agent may change what is in there now, so everything is relative to what is open.
        for name in INNER {
            // SAFETY: the name is a valid string.
            let made = check(unsafe { libc::mkdirat(directory.as_raw_fd(), name.as_ptr(), 0o700) });
            let is_new = match made {
                Ok(_) => true,
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => false,
                Err(e) => return Err(e.to_string()),
            };
            let inner = open_directory(Some(&directory), name, libc::O_RDONLY)?;
            if is_new {
                inner
                    .set_permissions(Permissions::from_mode(0o770))
                    .map_err(|e| e.to_string())?;
            }
            let path = path.join(name.to_str().expect("it is ASCII"));
            self.give(&inner, &path, Given::Files)?;
        }
        Ok(())
    }

    /// Also what is in it: files that an administrator has restored, as root or with the numbers of another system, or that
    /// the one who had it until now left.
    fn give(&self, directory: &File, path: &Path, given: Given) -> Result<(), String> {
        let text = |e: io::Error| e.to_string();
        let owner = directory.metadata().map_err(text)?.uid();
        let is_own = owner == self.account.uid;
        let is_foreign = !is_own && owner != 0 && Some(owner) != self.usual;
        // Somebody chose that one, such as the user of a host for a container. Or the files are from a system where the
        // user had another number, and the group the same. Earlier Agents took the files in both cases.
        if is_foreign && as_user::can_write(directory, self.account).map_err(text)? {
            take_over_content(directory, path, self.account, None, given);
            return Ok(());
        }
        let former = Some(owner).filter(|owner| !is_own && *owner != 0);
        // Before the directory, whose owner tells the next start that nothing of the former one is left.
        take_over_content(directory, path, self.account, former, given);
        if is_own {
            return Ok(());
        }
        // What the others may do there stays as it is.
        let group = (!is_foreign).then_some(self.account.gid);
        fchown(directory, Some(self.account.uid), group).map_err(text)?;
        log(&format!(
            "gave '{}' to the user of the Agent",
            path.display()
        ));
        Ok(())
    }
}
