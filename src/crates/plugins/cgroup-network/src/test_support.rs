// SPDX-License-Identifier: GPL-3.0-or-later
//! Fixtures of files.

use tempfile::TempDir;

/// A temporary directory with these files.
pub fn tree(files: &[(&str, &str)]) -> TempDir {
    let dir = tempfile::tempdir().unwrap();
    for (name, content) in files {
        let path = dir.path().join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, content).unwrap();
    }
    dir
}
