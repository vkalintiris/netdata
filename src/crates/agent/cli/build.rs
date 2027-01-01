// SPDX-License-Identifier: GPL-3.0-or-later
//! Links the icon and the version that Windows shows, which the packaging compiles.

use std::path::Path;

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-env-changed=NETDATA_BUILD_RESOURCES");
    if std::env::var("CARGO_CFG_TARGET_ENV").is_ok_and(|env| env == "msvc")
        && let Some(directory) = std::env::var_os("NETDATA_BUILD_RESOURCES")
    {
        let resources = Path::new(&directory).join("netdatacli.res");
        println!("cargo:rerun-if-changed={}", resources.display());
        println!("cargo:rustc-link-arg-bins={}", resources.display());
    }
}
