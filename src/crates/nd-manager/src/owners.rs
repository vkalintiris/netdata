// SPDX-License-Identifier: GPL-3.0-or-later

//! The directories of the Agent belong to the user that the configuration names, whoever had them before. When one gets
//! another owner, the files in it that belong to the former one or to root go along.
//!
//! Nobody else decides this: `tmpfiles.d` of the package names only `/run/netdata`, because at every start of the system it
//! would take the others away from a user with another name than `netdata`.

use crate::accounts;
use crate::launcher::Account;
use crate::setup::is_root;
use crate::state::{c_string, open_directory, open_trusted, take_over_content};
use crate::sys::check;
use crate::{links, log};
use std::collections::BTreeMap;
use std::ffi::CStr;
use std::fs::{File, Metadata, Permissions};
use std::io;
use std::os::fd::AsRawFd;
use std::os::unix::fs::{MetadataExt, PermissionsExt, fchown};
use std::path::Path;

/// The variables that name them.
const DIRECTORIES: [&str; 3] = ["NETDATA_CACHE_DIR", "NETDATA_LIB_DIR", "NETDATA_LOG_DIR"];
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
        if let Err(e) = owner.settle(path, variable == LIB) {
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
    fn settle(&self, path: &Path, has_inner: bool) -> Result<(), String> {
        // This follows links, but only to learn that nothing has to be done.
        let is_right = |path: &Path| path.metadata().is_ok_and(|m| m.uid() == self.account.uid);
        let mut below = INNER.iter().map(|name| name.to_str().expect("it is ASCII"));
        if is_right(path) && (!has_inner || below.all(|name| is_right(&path.join(name)))) {
            return Ok(());
        }
        let real = links::resolve(path)?;
        let (Some(parent), Some(name)) = (real.parent(), real.file_name()) else {
            return Err("it is not a path of a directory".into());
        };
        let parent = open_trusted(parent)?;
        let directory = open_directory(Some(&parent), &c_string(name)?, libc::O_RDONLY)?;
        self.give(&directory, path)?;
        if !has_inner {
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
            self.give(&inner, &path.join(name.to_str().expect("it is ASCII")))?;
        }
        Ok(())
    }

    fn give(&self, directory: &File, path: &Path) -> Result<(), String> {
        let meta = directory.metadata().map_err(|e| e.to_string())?;
        if meta.uid() == self.account.uid {
            return Ok(());
        }
        let is_foreign = meta.uid() != 0 && Some(meta.uid()) != self.usual;
        // Somebody chose that one, such as the user of a host for a container.
        if is_foreign && self.can_write(&meta) {
            return Ok(());
        }
        // The one who had it until now also has what is in it. Before the directory, whose owner tells the next start that
        // nothing is left to do.
        take_over_content(directory, path, self.account, meta.uid());
        // What the others may do there stays as it is.
        let group = (!is_foreign).then_some(self.account.gid);
        fchown(directory, Some(self.account.uid), group).map_err(|e| e.to_string())?;
        log(&format!(
            "gave '{}' to the user of the Agent",
            path.display()
        ));
        Ok(())
    }

    /// For a directory that is not its own.
    fn can_write(&self, meta: &Metadata) -> bool {
        let Account { gid, groups, .. } = self.account;
        let is_member = meta.gid() == *gid || groups.contains(&meta.gid());
        let mode = if is_member {
            meta.mode() >> 3
        } else {
            meta.mode()
        };
        mode & 0o3 == 0o3
    }
}
