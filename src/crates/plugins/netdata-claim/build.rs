// SPDX-License-Identifier: GPL-3.0-or-later

use std::path::Path;

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-env-changed=NETDATA_BUILD_RESOURCES");
    if std::env::var("CARGO_CFG_TARGET_ENV").is_ok_and(|env| env == "msvc") {
        // packaging/windows/build-rust.ps1 compiles the icon and the manifest
        if let Some(directory) = std::env::var_os("NETDATA_BUILD_RESOURCES") {
            let resources = Path::new(&directory).join("netdata_claim.res");
            println!("cargo:rerun-if-changed={}", resources.display());
            println!("cargo:rustc-link-arg-bins={}", resources.display());
            return;
        }
        // a user who starts the program is asked for elevation: claim.conf is under Program Files
        println!("cargo:rustc-link-arg-bins=/MANIFEST:EMBED");
        println!(
            "cargo:rustc-link-arg-bins=/MANIFESTUAC:level='requireAdministrator' uiAccess='false'"
        );
    }
}
