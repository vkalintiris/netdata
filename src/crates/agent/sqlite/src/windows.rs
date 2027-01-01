// SPDX-License-Identifier: GPL-3.0-or-later
//! The part of the crate for Windows; `unix.rs` has the same names. SQLite takes names as UTF-8 here, opens them with
//! its "win32" layer and locks as the C agent does on Windows, so both read the same files, the log included.

use std::path::{Path, PathBuf};

use rusqlite::types::Value;

/// What the number of a failed call of the system is called: that of `GetLastError()`.
pub(crate) const OS_ERROR: &str = "Windows error";

/// The bytes that name the file to SQLite. `None` for a name that has no UTF-8 form.
pub(crate) fn name_bytes(path: &Path) -> Option<&[u8]> {
    path.to_str().map(str::as_bytes)
}

/// The name as it stands in a URI after `file:`, not yet escaped.
pub(crate) fn uri_name(path: &Path) -> Option<Vec<u8>> {
    let name = path.to_str()?;
    // `//server/share` would be read as the host of the URI
    let name = match name.strip_prefix("//") {
        Some(rest) => format!(r"\\{rest}"),
        None => name.to_string(),
    };
    Some(name.into_bytes())
}

pub(crate) fn from_uri(uri: Vec<u8>) -> Option<PathBuf> {
    String::from_utf8(uri).ok().map(PathBuf::from)
}

/// The name as a parameter of `ATTACH`.
pub(crate) fn attach_name(path: &Path) -> rusqlite::Result<Value> {
    path.to_str()
        .map(|name| Value::Text(name.to_string()))
        .ok_or_else(|| rusqlite::Error::InvalidPath(path.to_path_buf()))
}
