// SPDX-License-Identifier: GPL-3.0-or-later
//! Whether a path is there, asked so that nobody waits for long. The paths are arguments of processes, so any user can
//! choose them, also one on a network file system whose server is gone.

use std::{
    ffi::OsStr,
    os::unix::ffi::OsStrExt as _,
    path::{Path, PathBuf},
};

use crate::aside::Aside;

pub struct Paths(Aside<PathBuf, bool>);

impl Default for Paths {
    fn default() -> Self {
        // This asks with the rights of the plugin, which may see more than the user of the process. All that others learn
        // is that this process has the name of its script and not of its interpreter.
        let exists = |path: &PathBuf| path.exists();
        Self(Aside::new("P[appspaths]", "the paths of scripts", exists))
    }
}

impl Paths {
    /// Whether an argument is the path of a file. False also when nobody can tell in time.
    pub fn exists(&mut self, path: &[u8]) -> bool {
        let path = Path::new(OsStr::from_bytes(path)).to_owned();
        self.0.ask(vec![path]) == [Some(true)]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_are_there_or_not() {
        let mut paths = Paths::default();
        assert!(paths.exists(b"/"));
        assert!(!paths.exists(b"/no/such/script"));
        assert!(paths.exists(b"/"));
    }
}
