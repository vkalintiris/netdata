// SPDX-License-Identifier: GPL-3.0-or-later

//! The directories the Agent writes to.

use crate::{ACCOUNT, GID, UID};
use nd_manager::setup::account;
use nd_manager::state::prepare;
use std::collections::BTreeMap;
use std::fs::{self, Permissions};
use std::os::unix::fs::{MetadataExt, PermissionsExt, chown, symlink};
use std::path::Path;

const TOP: &str = "/srv/state";

/// The owner, the group and the mode, or none if it does not exist.
fn owner(path: &str) -> Option<(u32, u32, u32)> {
    let meta = fs::symlink_metadata(path).ok()?;
    Some((meta.uid(), meta.gid(), meta.mode() & 0o7777))
}

fn make(path: &str, uid: u32, mode: u32) {
    fs::create_dir(path).unwrap();
    fs::set_permissions(path, Permissions::from_mode(mode)).unwrap();
    chown(path, Some(uid), Some(uid)).unwrap();
}

pub fn directories() {
    let account = account(ACCOUNT).unwrap().0;
    let run = |variable: &str, path: &str| {
        prepare(
            &BTreeMap::from([(variable.to_string(), path.to_string())]),
            &account,
        );
        owner(path)
    };
    let path = |name: &str| format!("{TOP}/{name}");
    make(TOP, 0, 0o755);

    unsafe { libc::umask(0o007) };
    for (variable, mode) in [
        ("NETDATA_CACHE_DIR", 0o755),
        ("NETDATA_LIB_DIR", 0o770),
        ("NETDATA_LOG_DIR", 0o755),
        ("NETDATA_RUN_DIR", 0o755),
    ] {
        let made = run(variable, &path(variable));
        assert_eq!(made, Some((UID, GID, mode)), "{variable}");
    }
    let config = run("NETDATA_USER_CONFIG_DIR", &path("config"));
    assert_eq!(config, None, "not a directory the Agent writes to");
    println!("ok   missing directories are created");

    make(&path("root"), 0, 0o700);
    make(&path("root/below"), 0, 0o700);
    assert_eq!(
        run("NETDATA_LIB_DIR", &path("root")),
        Some((UID, GID, 0o700))
    );
    assert_eq!(owner(&path("root/below")), Some((0, 0, 0o700)));
    println!("ok   a directory of root is given to the account, but nothing in it");

    make(&path("service"), 0, 0o775);
    assert_eq!(
        run("NETDATA_RUN_DIR", &path("service")),
        Some((0, 0, 0o775))
    );
    make(&path("others"), 9, 0o700);
    assert_eq!(run("NETDATA_LIB_DIR", &path("others")), Some((9, 9, 0o700)));
    println!("ok   those of the service manager and of other users stay as they are");

    // Each of these leads to a directory of root's that the account must not get.
    make(&path("prey"), 0, 0o700);
    make(&path("prey/inner"), 0, 0o700);
    symlink(path("prey"), path("link")).unwrap();
    symlink(path("new"), path("dangling")).unwrap();
    for name in ["link", "link/inner", "dangling", "prey/../prey", "link/new"] {
        run("NETDATA_CACHE_DIR", &path(name));
    }
    for (name, uid, mode) in [
        ("theirs", UID, 0o755),
        ("group", 0, 0o775),
        ("sticky", 0, 0o1777),
    ] {
        make(&path(name), uid, mode);
        make(&path(&format!("{name}/prey")), 0, 0o700);
        make(&path(&format!("{name}/middle")), 0, 0o755);
        make(&path(&format!("{name}/middle/prey")), 0, 0o700);
        for below in ["prey", "middle/prey"] {
            let found = run("NETDATA_CACHE_DIR", &path(&format!("{name}/{below}")));
            assert_eq!(found, Some((0, 0, 0o700)), "{name}/{below}");
        }
        let made = run("NETDATA_CACHE_DIR", &path(&format!("{name}/new")));
        assert_eq!(made, None, "{name}");
    }
    assert_eq!(owner(&path("prey")), Some((0, 0, 0o700)));
    assert_eq!(owner(&path("prey/inner")), Some((0, 0, 0o700)));
    assert!(!Path::new(&path("new")).exists() && !Path::new(&path("prey/new")).exists());
    println!("ok   neither links nor directories that others can change lead anywhere");

    // What it cannot do stops nothing.
    fs::write(path("file"), "").unwrap();
    for bad in ["file", "file/below", "none/below"] {
        run("NETDATA_CACHE_DIR", &path(bad));
    }
    run("NETDATA_CACHE_DIR", "/proc/new");
    run("NETDATA_CACHE_DIR", "relative");
    run("NETDATA_CACHE_DIR", "/");
    assert_eq!(owner("/").unwrap().0, 0);
    make(&path("kept"), 0, 0o700);
    without_chown();
    assert_eq!(run("NETDATA_LIB_DIR", &path("kept")), Some((0, 0, 0o700)));
    println!("ok   what cannot be done is left");
}

fn without_chown() {
    let header = [0x2008_0522u32, 0];
    let mut sets = [0u32; 6];
    unsafe {
        let got = libc::syscall(libc::SYS_capget, header.as_ptr(), sets.as_mut_ptr());
        assert_eq!(got, 0);
        sets[0] &= !1;
        let set = libc::syscall(libc::SYS_capset, header.as_ptr(), sets.as_ptr());
        assert_eq!(set, 0);
    }
}
