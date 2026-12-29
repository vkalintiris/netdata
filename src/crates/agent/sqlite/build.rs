// SPDX-License-Identifier: GPL-3.0-or-later
//! Builds the recovery of damaged databases, see `vendor/recover.c`.
fn main() {
    // libsqlite3-sys tells where the sources of the bundled SQLite are.
    let sqlite =
        std::env::var("DEP_SQLITE3_INCLUDE").expect("the bundled SQLite of libsqlite3-sys");
    for file in [
        "recover.c",
        "sqlite3recover.c",
        "sqlite3recover.h",
        "dbdata.c",
    ] {
        println!("cargo:rerun-if-changed=vendor/{file}");
    }
    cc::Build::new()
        .file("vendor/recover.c")
        .include("vendor")
        .include(sqlite)
        // as packaging/cmake/Modules/NetdataSQLite.cmake builds the SQLite of the C daemon
        .define("SQLITE_ENABLE_MEMORY_MANAGEMENT", None)
        .define("SQLITE_OMIT_LOAD_EXTENSION", None)
        .define("SQLITE_ENABLE_DBSTAT_VTAB", None)
        .define("SQLITE_ENABLE_DBPAGE_VTAB", None)
        // everything of this copy is private, so most of it is unused
        .warnings(false)
        .compile("nd_sqlite_recover");
}
