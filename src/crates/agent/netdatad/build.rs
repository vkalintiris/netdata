// SPDX-License-Identifier: GPL-3.0-or-later
//! Finds the version of Netdata as `packaging/cmake/Modules/NetdataVersion.cmake` does: `git describe` in a checkout, else
//! `packaging/version`. A build that sets `NETDATA_BUILD_VERSION` decides itself.
//!
//! It also takes the versions of some linked crates from `Cargo.lock`, for `-W buildinfo`.

use std::collections::{BTreeMap, BTreeSet};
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

/// The crates whose versions are told, and the variable of each.
const LIBRARIES: [(&str, &str); 8] = [
    ("lz4_flex", "NETDATA_LIB_LZ4_FLEX"),
    ("zstd-sys", "NETDATA_LIB_ZSTD"),
    ("flate2", "NETDATA_LIB_FLATE2"),
    ("brotli", "NETDATA_LIB_BROTLI"),
    ("prost", "NETDATA_LIB_PROST"),
    ("rustls", "NETDATA_LIB_RUSTLS"),
    ("ring", "NETDATA_LIB_RING"),
    ("aws-lc-rs", "NETDATA_LIB_AWS_LC_RS"),
];

/// Every version of every crate that this package needs, directly or not, from the text of a `Cargo.lock`. The lock
/// file is that of the workspace, and other members may use other versions.
fn locked(lock: &str) -> BTreeMap<&str, BTreeSet<&str>> {
    let mut packages: BTreeMap<&str, Vec<(&str, Vec<&str>)>> = BTreeMap::new();
    for package in lock.split("[[package]]").skip(1) {
        let text = |key: &str| {
            package.lines().find_map(|line| {
                line.strip_prefix(key)?
                    .strip_prefix(" = \"")?
                    .strip_suffix('"')
            })
        };
        let (Some(name), Some(version)) = (text("name"), text("version")) else {
            continue;
        };
        // ` "name",`, or ` "name version",` when there are several
        let needs = package
            .lines()
            .filter_map(|line| line.strip_prefix(" \"")?.strip_suffix("\","))
            .collect();
        packages.entry(name).or_default().push((version, needs));
    }
    let mut found: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();
    let mut wanted = vec![env!("CARGO_PKG_NAME")];
    while let Some(need) = wanted.pop() {
        let mut words = need.split(' ');
        let name = words.next().unwrap_or_default();
        let only = words.next();
        for (version, needs) in packages.get(name).into_iter().flatten() {
            if only.is_none_or(|only| only == *version)
                && found.entry(name).or_default().insert(version)
            {
                wanted.extend(needs);
            }
        }
    }
    found
}

/// Without the file there are no versions, and that is no error.
fn libraries(workspace: &Path) {
    let file = workspace.join("Cargo.lock");
    let Ok(lock) = std::fs::read_to_string(&file) else {
        return;
    };
    println!("cargo:rerun-if-changed={}", file.display());
    let found = locked(&lock);
    for (name, variable) in LIBRARIES {
        let versions: Vec<&&str> = found.get(name).into_iter().flatten().collect();
        // of two versions nobody could say which one does the work
        if let [version] = versions.as_slice() {
            // `2.1.2+zstd.1.5.7`: the second is that of the C library
            let version = version.split_once("+zstd.").map_or(**version, |(_, c)| c);
            println!("cargo:rustc-env={variable}={version}");
        }
    }
}

/// The icon and the version that Windows shows, which the packaging compiles.
fn resources() {
    println!("cargo:rerun-if-env-changed=NETDATA_BUILD_RESOURCES");
    if std::env::var("CARGO_CFG_TARGET_ENV").is_ok_and(|env| env == "msvc")
        && let Some(directory) = std::env::var_os("NETDATA_BUILD_RESOURCES")
    {
        let resources = Path::new(&directory).join("netdata.res");
        println!("cargo:rerun-if-changed={}", resources.display());
        println!("cargo:rustc-link-arg-bins={}", resources.display());
    }
}

fn main() {
    resources();
    println!("cargo:rerun-if-env-changed={VARIABLE}");
    println!("cargo:rerun-if-changed=build.rs");
    // stack traces of signals are named only by the same build, and not every linker writes its id. That of Apple does, and
    // does not know the option
    let is_apple = std::env::var("CARGO_CFG_TARGET_VENDOR").is_ok_and(|vendor| vendor == "apple");
    if std::env::var_os("CARGO_CFG_UNIX").is_some() && !is_apple {
        println!("cargo:rustc-link-arg=-Wl,--build-id=sha1");
    }
    let own = std::env::var_os("CARGO_MANIFEST_DIR").map(PathBuf::from);
    if let Some(workspace) = own.as_deref().and_then(|own| own.ancestors().nth(2)) {
        libraries(workspace);
    }
    if std::env::var_os(VARIABLE).is_some_and(|version| !version.is_empty()) {
        return;
    }
    let root = own.as_deref().and_then(|own| own.ancestors().nth(4));
    if let Some(version) = root.and_then(|root| described(root).or_else(|| packaged(root))) {
        println!("cargo:rustc-env={VARIABLE}={version}");
    }
}
