// SPDX-License-Identifier: GPL-3.0-or-later
//! A host made of files under a temporary directory, and the modules that run over it.

use std::path::Path;

use nd_collect::{ModuleDef, Rig, modules};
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

/// Writes files in a directory of the host.
pub fn write_all(host: &Path, dir: &str, files: &[(&str, &str)]) {
    for (file, text) in files {
        write(host, &format!("{dir}/{file}"), text);
    }
}

/// The counters of these interfaces, as the host sees them.
pub fn net_dev(host: &Path, names: &[&str]) {
    let mut text = String::from("Inter-|\n face |\n");
    for name in names {
        text += &format!("{name}: 1000000 2000 3 4 5 6 7 8 500000 1000 11 12 13 14 15 16\n");
    }
    write(host, "proc/1/net/dev", &text);
}

/// A module that has collected once.
pub fn collected<'a>(
    name: &str,
    host: &TempDir,
    options: impl IntoIterator<Item = (&'a str, &'a str, &'a str)>,
) -> Rig {
    let mut rig = Rig::start(module(name), host.path(), options).unwrap();
    rig.collect().unwrap();
    rig
}

/// A helper or a table of the tests of cgroups.
pub fn cgroup_fixture(name: &str) -> String {
    format!(
        "{}/tests/fixtures/cgroups/{name}",
        env!("CARGO_MANIFEST_DIR")
    )
}
