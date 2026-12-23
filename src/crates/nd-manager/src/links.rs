// SPDX-License-Identifier: GPL-3.0-or-later

//! Links that lead to a directory.
//!
//! An administrator may move a directory to a larger disk and leave a link. But whoever can change a directory can put a
//! link there too, for example to `/root`, and a process of root must not follow it.

use std::ffi::OsString;
use std::io;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

/// As many as the kernel follows.
const MAX_LINKS: usize = 40;

/// The path without links. An error if one of them is in a directory that others than root can change, or below one.
///
/// The directories of the result are not trusted because of this. Who opens it has to check them, and to follow nothing.
pub fn resolve(path: &Path) -> Result<PathBuf, String> {
    if !path.is_absolute() {
        return Err("the path is not absolute".into());
    }
    let parts = |path: &Path| -> Vec<OsString> { path.iter().rev().map(Into::into).collect() };
    let mut real = PathBuf::from("/");
    let mut is_trusted = true;
    let mut links = 0;
    let mut left = parts(path);
    while let Some(part) = left.pop() {
        if part == ".." {
            real.pop();
            continue;
        }
        let above = real.metadata().map_err(|e| e.to_string())?;
        is_trusted &= above.uid() == 0 && above.mode() & 0o022 == 0;
        // The root directory takes the place of all before it.
        let next = real.join(part);
        let meta = next.symlink_metadata().map_err(|e| e.to_string())?;
        if !meta.is_symlink() {
            real = next;
            continue;
        }
        if !is_trusted {
            return Err(format!(
                "'{}' is a link, and users other than root can change a directory above it",
                next.display()
            ));
        }
        links += 1;
        if links > MAX_LINKS {
            return Err(io::Error::from_raw_os_error(libc::ELOOP).to_string());
        }
        left.extend(parts(&next.read_link().map_err(|e| e.to_string())?));
    }
    Ok(real)
}
