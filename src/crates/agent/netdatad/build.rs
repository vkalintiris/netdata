// SPDX-License-Identifier: GPL-3.0-or-later
//! Finds the version of Netdata as `packaging/cmake/Modules/NetdataVersion.cmake` does: `git describe` in a checkout, else
//! `packaging/version`. A build that sets `NETDATA_BUILD_VERSION` decides itself.

use std::path::{Path, PathBuf};
use std::process::Command;

const VARIABLE: &str = "NETDATA_BUILD_VERSION";

fn git(root: &Path, arguments: &[&str]) -> Option<String> {
    let mut command = Command::new("git");
    let output = command.args(arguments).current_dir(root).output().ok()?;
    let text = String::from_utf8(output.stdout).ok()?;
    let text = text.trim();
    (output.status.success() && !text.is_empty()).then(|| text.to_owned())
}

/// Asks git only when the sources have a `.git` of their own: those of a tarball can lie in another repository.
fn described(root: &Path) -> Option<String> {
    if !root.join(".git").exists() {
        return None;
    }
    let version = git(root, &["describe"])?;
    // it gets a line with each commit and each switch of branches
    if let Some(log) = git(root, &["rev-parse", "--git-path", "logs/HEAD"]) {
        let log = root.join(log);
        if log.exists() {
            println!("cargo:rerun-if-changed={}", log.display());
        }
    }
    Some(version)
}

fn packaged(root: &Path) -> Option<String> {
    let file = root.join("packaging/version");
    let text = std::fs::read_to_string(&file).ok()?;
    println!("cargo:rerun-if-changed={}", file.display());
    let version = text.lines().next()?.trim();
    (!version.is_empty()).then(|| version.to_owned())
}

fn main() {
    println!("cargo:rerun-if-env-changed={VARIABLE}");
    println!("cargo:rerun-if-changed=build.rs");
    if std::env::var_os(VARIABLE).is_some_and(|version| !version.is_empty()) {
        return;
    }
    let root = std::env::var_os("CARGO_MANIFEST_DIR").map(PathBuf::from);
    let root = root.as_deref().and_then(|own| own.ancestors().nth(4));
    if let Some(version) = root.and_then(|root| described(root).or_else(|| packaged(root))) {
        println!("cargo:rustc-env={VARIABLE}={version}");
    }
}
