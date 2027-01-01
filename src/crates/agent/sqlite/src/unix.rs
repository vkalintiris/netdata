// SPDX-License-Identifier: GPL-3.0-or-later
//! The part of the crate for Unix; `windows.rs` has the same names.

use std::ffi::OsString;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};

use rusqlite::types::Value;

/// What the number of a failed call of the system is called.
pub(crate) const OS_ERROR: &str = "OS errno";

/// The bytes that name the file to SQLite.
pub(crate) fn name_bytes(path: &Path) -> Option<&[u8]> {
    Some(path.as_os_str().as_bytes())
}

/// The name as it stands in a URI after `file:`, not yet escaped.
pub(crate) fn uri_name(path: &Path) -> Option<Vec<u8>> {
    Some(path.as_os_str().as_bytes().to_vec())
}

pub(crate) fn from_uri(uri: Vec<u8>) -> Option<PathBuf> {
    Some(OsString::from_vec(uri).into())
}

/// The name as a parameter of `ATTACH`. A blob keeps the bytes of a path that is not UTF-8, which C pastes into the
/// statement as they are.
pub(crate) fn attach_name(path: &Path) -> rusqlite::Result<Value> {
    Ok(Value::Blob(path.as_os_str().as_bytes().to_vec()))
}
