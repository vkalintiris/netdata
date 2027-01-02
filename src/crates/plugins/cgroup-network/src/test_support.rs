// SPDX-License-Identifier: GPL-3.0-or-later
//! Fixtures of files.

use tempfile::TempDir;

/// A temporary directory with these files.
pub fn tree(files: &[(&str, &str)]) -> TempDir {
    let dir = tempfile::tempdir().unwrap();
    nd_test::write_files(dir.path(), files);
    dir
}
