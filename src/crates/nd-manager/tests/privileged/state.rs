// SPDX-License-Identifier: GPL-3.0-or-later

//! The directories the Agent writes to.

use crate::{ACCOUNT, GID, UID};
use nd_manager::setup::account;
use nd_manager::state::{prepare, take_over_files};
use std::collections::BTreeMap;
use std::fs::{self, Permissions};
use std::os::unix::fs::{MetadataExt, PermissionsExt, chown, symlink};
use std::os::unix::net::UnixListener;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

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

/// run-privileged.sh mounts three file systems here: `lib`, and below it `volume`, which is a part of the same one, and
/// `tmpfs`.
const TAKEN: &str = "/srv/taken";

/// The Agent's user can put anything into the directories of the Agent, and root changes owners there.
pub fn files() {
    let account = account(ACCOUNT).unwrap().0;
    let path = |name: &str| format!("{TAKEN}/{name}");
    let file = |name: &str, uid: u32, mode: u32| {
        fs::write(path(name), name).unwrap();
        chown(path(name), Some(uid), Some(uid)).unwrap();
        fs::set_permissions(path(name), Permissions::from_mode(mode)).unwrap();
    };
    let set = |variable: &str, value: &str| unsafe { std::env::set_var(variable, value) };
    set("NETDATA_LIB_DIR", &path("lib"));
    set("NETDATA_CACHE_DIR", &path("missing"));
    set("NETDATA_LOG_DIR", &path("missing"));
    set("NETDATA_RUN_DIR", &path("missing"));
    take_over_files(&account, None);
    assert!(!Path::new(&path("missing")).exists());

    chown(path("lib"), Some(UID), Some(0)).unwrap();
    make(&path("lib/traps"), 0, 0o700);
    make(&path("lib/traps/job"), 0, 0o700);
    file("lib/traps/job/journal", 0, 0o640);
    file("lib/setuid", 0, 0o4755);
    make(&path("lib/others"), 9, 0o700);
    file("lib/others/file", 9, 0o600);
    file("lib/own", UID, 0o600);
    take_over_files(&account, None);
    for (name, uid, gid, mode) in [
        ("lib", UID, 0, 0o755),
        ("lib/traps", UID, 0, 0o700),
        ("lib/traps/job", UID, 0, 0o700),
        ("lib/traps/job/journal", UID, 0, 0o640),
        ("lib/setuid", UID, 0, 0o755),
        ("lib/others", 9, 9, 0o700),
        ("lib/others/file", 9, 9, 0o600),
        ("lib/own", UID, UID, 0o600),
    ] {
        assert_eq!(owner(&path(name)), Some((uid, gid, mode)), "{name}");
    }
    println!("ok   files of root are given to the account, and those of others are not");

    make(&path("prey"), 0, 0o700);
    file("prey/file", 0, 0o600);
    symlink(path("prey"), path("lib/link")).unwrap();
    symlink(path("prey/file"), path("lib/file-link")).unwrap();
    file("lib/two-names", 0, 0o600);
    fs::hard_link(path("lib/two-names"), path("lib/own-name")).unwrap();
    let node = |name: &str, kind: libc::mode_t| {
        let name = std::ffi::CString::new(path(name)).unwrap();
        // SAFETY: the path is a valid string.
        assert_eq!(
            unsafe { libc::mknod(name.as_ptr(), kind | 0o600, 0x103) },
            0
        );
    };
    node("lib/device", libc::S_IFCHR);
    node("lib/pipe", libc::S_IFIFO);
    let _socket = UnixListener::bind(path("lib/socket")).unwrap();
    take_over_files(&account, None);
    for name in [
        "prey",
        "prey/file",
        "lib/link",
        "lib/file-link",
        "lib/two-names",
        "lib/own-name",
        "lib/device",
        "lib/pipe",
        "lib/socket",
    ] {
        assert_eq!(owner(&path(name)).unwrap().0, 0, "{name}");
    }
    println!("ok   no link and no file with two names leads to a file of somebody else");

    let device = |name: &str| fs::metadata(path(name)).unwrap().dev();
    assert_eq!(device("lib"), device("lib/volume"));
    assert_ne!(device("lib"), device("lib/tmpfs"));
    for name in ["lib/volume", "lib/tmpfs"] {
        file(&format!("{name}/file"), 0, 0o600);
    }
    take_over_files(&account, None);
    for name in ["lib/volume", "lib/tmpfs"] {
        assert_eq!(owner(&path(name)).unwrap().0, 0, "{name}");
        let below = owner(&path(&format!("{name}/file")));
        assert_eq!(below.unwrap().0, 0, "{name}");
    }
    println!("ok   other file systems are not entered");

    let mut deep = path("lib/deep");
    let mut levels = Vec::new();
    for _ in 0..70 {
        make(&deep, 0, 0o755);
        levels.push(deep.clone());
        deep += "/d";
    }
    take_over_files(&account, None);
    assert_eq!(owner(&levels[60]).unwrap().0, UID);
    assert_eq!(owner(&levels[69]).unwrap().0, 0);
    println!("ok   the depth has a limit");

    symlink(path("prey"), path("cache")).unwrap();
    make(&path("theirs"), UID, 0o755);
    make(&path("theirs/log"), 0, 0o755);
    file("theirs/log/file", 0, 0o600);
    set("NETDATA_CACHE_DIR", &path("cache"));
    set("NETDATA_LOG_DIR", &path("theirs/log"));
    take_over_files(&account, None);
    for name in ["prey", "prey/file", "theirs/log", "theirs/log/file"] {
        assert_eq!(owner(&path(name)).unwrap().0, 0, "{name}");
    }
    println!("ok   the directory itself must be where only root can put it");

    set("NETDATA_CACHE_DIR", &path("former"));
    set("NETDATA_LOG_DIR", &path("missing"));
    make(&path("former"), 8, 0o750);
    make(&path("former/below"), 8, 0o750);
    file("former/below/file", 8, 0o600);
    file("former/below/others", 9, 0o600);
    take_over_files(&account, None);
    assert_eq!(owner(&path("former/below/file")).unwrap().0, 8);
    take_over_files(&account, Some(8));
    for (name, uid) in [
        ("former", UID),
        ("former/below", UID),
        ("former/below/file", UID),
        ("former/below/others", 9),
    ] {
        assert_eq!(owner(&path(name)).unwrap().0, uid, "{name}");
    }
    println!("ok   files of a former user go along");

    set("NETDATA_CACHE_DIR", &path("missing"));
    race(&account);
}

/// Exchanges a file with a link to one of root's, and a directory with a link to its directory, all the time.
fn race(account: &nd_manager::launcher::Account) {
    let lib = format!("{TAKEN}/race");
    make(&lib, UID, 0o755);
    unsafe { std::env::set_var("NETDATA_LIB_DIR", &lib) };
    let path = |name: &str| format!("{lib}/{name}");
    symlink(format!("{TAKEN}/prey/file"), path("file-link")).unwrap();
    symlink(format!("{TAKEN}/prey"), path("dir-link")).unwrap();
    make(&path("dir"), 0, 0o755);
    fs::write(path("file"), "").unwrap();
    let done = AtomicBool::new(false);
    std::thread::scope(|scope| {
        scope.spawn(|| {
            let names = |a: &str, b: &str| [a, b].map(|n| std::ffi::CString::new(path(n)).unwrap());
            let pairs = [names("file", "file-link"), names("dir", "dir-link")];
            while !done.load(Ordering::Relaxed) {
                for [a, b] in &pairs {
                    // SAFETY: the paths are valid strings.
                    unsafe {
                        libc::syscall(
                            libc::SYS_renameat2,
                            libc::AT_FDCWD,
                            a.as_ptr(),
                            libc::AT_FDCWD,
                            b.as_ptr(),
                            libc::RENAME_EXCHANGE,
                        )
                    };
                }
            }
        });
        for _ in 0..500 {
            for name in ["file", "file-link", "dir", "dir-link"] {
                let _ = std::os::unix::fs::lchown(path(name), Some(0), Some(0));
            }
            take_over_files(account, None);
        }
        done.store(true, Ordering::Relaxed);
    });
    for name in ["prey", "prey/file"] {
        let found = owner(&format!("{TAKEN}/{name}")).unwrap().0;
        assert_eq!(found, 0, "{name}");
    }
    println!("ok   nor does exchanging files meanwhile");
}
