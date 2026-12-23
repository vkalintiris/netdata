// SPDX-License-Identifier: GPL-3.0-or-later

//! What stays of the earlier installation when the new Agent runs.

use super::STATIC;
use super::dir::{Dir, Kind, shown};
use crate::say;
use crate::sys::check;
use std::collections::HashSet;
use std::ffi::{CStr, OsStr};
use std::fs::Permissions;
use std::io;
use std::os::fd::AsRawFd;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};

const CAPABILITIES: &CStr = c"security.capability";
const MAX_DEPTH: usize = 32;
/// Who has more of them has understood after these.
const MAX_REPORTED: usize = 20;

#[derive(Default)]
struct Privileges {
    removed: usize,
    /// Where others than root can change names, a name can stand for a file of the system.
    left: Vec<PathBuf>,
}

/// Its programs with the rights of root get no updates any more, so each error that is found in them would stay open.
pub fn remove_privileges() {
    let path = Path::new(STATIC);
    let mut found = Privileges::default();
    if let Err(e) = Dir::open(path)
        .and_then(|dir| search(&dir, path, true, 0, &mut found).map_err(|e| e.to_string()))
    {
        say!("Cannot look for programs with the rights of root in {STATIC}: {e}");
    }
    if found.removed > 0 {
        say!(
            "Took the rights of root from {} programs in {STATIC}, because nobody updates them any more",
            found.removed
        );
    }
    for path in found.left.iter().take(MAX_REPORTED) {
        say!(
            "Look at {}: it gives others the rights of its owner, and nobody updates it",
            shown(path)
        );
    }
}

fn search(
    dir: &Dir,
    path: &Path,
    is_safe: bool,
    depth: usize,
    found: &mut Privileges,
) -> io::Result<()> {
    let meta = dir.0.metadata()?;
    let others = if meta.gid() == 0 { 0o002 } else { 0o022 };
    let is_safe = is_safe && meta.uid() == 0 && meta.mode() & others == 0;
    for name in dir.names()? {
        let path = path.join(OsStr::from_bytes(name.to_bytes()));
        let Some(entry) = dir.entry(&name)? else {
            continue;
        };
        match entry.kind {
            Kind::Directory if depth < MAX_DEPTH => {
                if let Ok(below) = dir.sub(&name) {
                    search(&below, &path, is_safe, depth + 1, found)?;
                }
            }
            Kind::File => {
                let Ok(file) = dir.read(&name) else {
                    continue;
                };
                let mode = file.metadata()?.mode();
                // SAFETY: the name is a valid string, and no buffer is given.
                let has_capabilities = unsafe {
                    let none = std::ptr::null_mut();
                    libc::fgetxattr(file.as_raw_fd(), CAPABILITIES.as_ptr(), none, 0) > 0
                };
                if mode & 0o6000 == 0 && !has_capabilities {
                    continue;
                }
                if !is_safe {
                    found.left.push(path);
                    continue;
                }
                if has_capabilities {
                    // SAFETY: the name is a valid string.
                    check(unsafe { libc::fremovexattr(file.as_raw_fd(), CAPABILITIES.as_ptr()) })?;
                }
                if mode & 0o6000 != 0 {
                    file.set_permissions(Permissions::from_mode(mode & 0o1777))?;
                }
                found.removed += 1;
            }
            _ => {}
        }
    }
    Ok(())
}

/// The directories of the earlier Agent where users may have put something, and where that belongs now.
const PLUGINS: [&str; 5] = [
    "usr/libexec/netdata/plugins.d",
    "usr/lib/netdata/plugins.d",
    "usr/libexec/netdata/charts.d",
    "usr/libexec/netdata/python.d",
    "usr/libexec/netdata/node.d",
];
/// The files of a static installation.
const MANIFEST: &str = "system/package-manifest";

/// The files that no earlier package had, so the new Agent does not have them either. The package manager has removed the
/// others.
pub fn report_plugins(is_static: bool) {
    let root = Path::new(if is_static { STATIC } else { "/" });
    let mut known = HashSet::new();
    if is_static {
        let Ok(Some(manifest)) = crate::files::read(&root.join(MANIFEST)) else {
            return;
        };
        let manifest = String::from_utf8_lossy(&manifest).into_owned();
        let names = manifest.lines().map(|line| line.trim_start_matches("./"));
        known = names.map(|name| root.join(name)).collect();
    }
    let mut found = Vec::new();
    for directory in PLUGINS {
        let path = root.join(directory);
        // Of the package itself, some programs are there too.
        if let Ok(dir) = Dir::open(&path) {
            list(&dir, &path, 0, &known, &mut found);
        }
    }
    let more = found.len().saturating_sub(MAX_REPORTED);
    for path in found.iter().take(MAX_REPORTED) {
        say!(
            "Look at {}: it is not from Netdata, and the new Agent does not run it. Plugins of your own belong in {}/custom-plugins.d",
            shown(path),
            super::CONFIG
        );
    }
    if more > 0 {
        say!("There are {more} more such files in these directories");
    }
}

fn list(dir: &Dir, path: &Path, depth: usize, known: &HashSet<PathBuf>, found: &mut Vec<PathBuf>) {
    for name in dir.names().unwrap_or_default() {
        // Python made this one, for files of others.
        if name.to_bytes() == b"__pycache__" {
            continue;
        }
        let path = path.join(OsStr::from_bytes(name.to_bytes()));
        match dir.entry(&name).ok().flatten().map(|entry| entry.kind) {
            Some(Kind::Directory) if depth < MAX_DEPTH => {
                if let Ok(below) = dir.sub(&name) {
                    list(&below, &path, depth + 1, known, found);
                }
            }
            Some(Kind::File | Kind::Link) if !known.contains(&path) => found.push(path),
            _ => {}
        }
    }
}
