// SPDX-License-Identifier: GPL-3.0-or-later
//! A host made of files under a temporary directory, and the modules that run over it.

use std::path::Path;

use nd_collect::{ModuleDef, modules};
use tempfile::TempDir;

/// The module of the daemon with this name.
pub fn module(name: &str) -> &'static ModuleDef {
    modules::ALL.iter().find(|m| m.name == name).unwrap()
}

/// A host with these files.
pub fn host(files: &[(&str, &str)]) -> TempDir {
    let dir = tempfile::tempdir().unwrap();
    nd_test::write_files(dir.path(), files);
    dir
}

/// Writes one file of the host, also again.
pub fn write(host: &Path, path: &str, text: &str) {
    nd_test::write_files(host, &[(path, text)]);
}
