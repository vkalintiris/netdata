// SPDX-License-Identifier: GPL-3.0-or-later

//! The directories the Agent writes to.

use crate::{ACCOUNT, EXTRA_GROUP, GID, TIME_LIMIT, UID};
use nd_manager::setup::account;
use nd_manager::state::{prepare, take_over_files};
use std::collections::BTreeMap;
use std::fs::{self, File, Permissions};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{MetadataExt, PermissionsExt, chown, symlink};
use std::os::unix::net::UnixListener;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

const TOP: &str = "/srv/state";

/// The owner, the group and the mode, or none if it does not exist.
pub fn owner(path: &str) -> Option<(u32, u32, u32)> {
    let meta = fs::symlink_metadata(path).ok()?;
    Some((meta.uid(), meta.gid(), meta.mode() & 0o7777))
}

pub fn make(path: &str, uid: u32, mode: u32) {
    fs::create_dir(path).unwrap();
    fs::set_permissions(path, Permissions::from_mode(mode)).unwrap();
    chown(path, Some(uid), Some(uid)).unwrap();
}

/// A new file. Its text is its path.
pub fn file_at(path: &str, uid: u32, mode: u32) {
    fs::write(path, path).unwrap();
    chown(path, Some(uid), Some(uid)).unwrap();
    fs::set_permissions(path, Permissions::from_mode(mode)).unwrap();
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

    // Each has files of root, of the owner and of somebody else.
    for (name, uid, mode) in [
        ("root", 0, 0o700),
        ("others", 9, 0o755),
        ("group", 9, 0o775),
        ("everybody", 9, 0o777),
        ("only-enter", 9, 0o771),
    ] {
        make(&path(name), uid, mode);
        for owner in [0, 8, 9] {
            file_at(&path(&format!("{name}/{owner}")), owner, 0o600);
        }
    }
    let inside = |name: &str| {
        [0, 8, 9].map(|file| owner(&path(&format!("{name}/{file}"))).expect("a file").0)
    };
    let found = run("NETDATA_LIB_DIR", &path("root"));
    assert_eq!(found, Some((UID, GID, 0o700)));
    assert_eq!(inside("root"), [UID, UID, UID]);
    println!("ok   a directory of root is given to the account, with the files in it");
    for name in ["others", "only-enter"] {
        let (_, gid, mode) = owner(&path(name)).unwrap();
        let found = run("NETDATA_CACHE_DIR", &path(name));
        assert_eq!(found, Some((UID, gid, mode)), "{name}");
        assert_eq!(inside(name), [UID, UID, UID], "{name}");
    }
    println!("ok   and one of another user");
    chown(path("group"), None, Some(EXTRA_GROUP)).unwrap();
    for (name, gid, mode) in [("group", EXTRA_GROUP, 0o775), ("everybody", 9, 0o777)] {
        let found = run("NETDATA_CACHE_DIR", &path(name));
        assert_eq!(found, Some((9, gid, mode)), "{name}");
        assert_eq!(inside(name), [UID, UID, UID], "{name}");
    }
    println!("ok   but of one where the account can write only what is in it");
    // The bits say that others may only look.
    let access = |name: &str, uid: u32| {
        make(&path(name), 9, 0o755);
        file_at(&path(&format!("{name}/0")), 0, 0o600);
        allow(&path(name), uid);
        run("NETDATA_CACHE_DIR", &path(name));
        [name.to_owned(), format!("{name}/0")].map(|name| owner(&path(&name)).unwrap().0)
    };
    assert_eq!(access("listed", UID), [9, UID]);
    assert_eq!(access("other-listed", 8), [UID, UID]);
    println!("ok   which an access list can say too");

    // From a system where the user had another number, and the group the same.
    make(&path("restored"), 4711, 0o770);
    make(&path("restored/cloud.d"), 4711, 0o770);
    make(&path("restored/below"), 4711, 0o770);
    let keys = ["key", "cloud.d/key", "below/key"].map(|name| path(&format!("restored/{name}")));
    keys.iter().for_each(|key| file_at(key, 4711, 0o600));
    for name in ["restored", "restored/cloud.d"] {
        chown(path(name), None, Some(GID)).unwrap();
    }
    run("NETDATA_LIB_DIR", &path("restored"));
    assert_eq!(keys.map(|key| owner(&key).unwrap().0), [UID, UID, 4711]);
    println!("ok   such as the private key of a claim");

    // An administrator has restored something, as root or with the numbers of another system.
    for (variable, name, expected, former) in [
        ("NETDATA_CACHE_DIR", "cache", [UID, UID, UID], 0),
        ("NETDATA_LOG_DIR", "log", [UID, 0, 0], 0),
        ("NETDATA_LIB_DIR", "lib", [UID, 0, 0], 0),
        ("NETDATA_LIB_DIR", "lib/registry", [UID, 0, 0], 0),
        ("NETDATA_CACHE_DIR", "cache", [UID, UID, UID], 4711),
        ("NETDATA_LIB_DIR", "lib", [UID, 4711, 4711], 4711),
        ("NETDATA_LIB_DIR", "lib/cloud.d", [UID, 4711, 4711], 4711),
    ] {
        if !Path::new(&path(name)).exists() {
            make(&path(name), UID, 0o755);
        }
        let names = ["file", "below", "below/file"].map(|below| {
            path(&format!("{name}/{below}").replace("below", &format!("below-{former}")))
        });
        file_at(&names[0], former, 0o600);
        make(&names[1], former, 0o700);
        file_at(&names[2], former, 0o600);
        run(variable, &path(name.split('/').next().unwrap()));
        assert_eq!(
            names.map(|name| owner(&name).unwrap().0),
            expected,
            "{name}"
        );
    }
    println!("ok   files of others in its own directories go to the account");

    // The end comes when the first file has changed, and the next start does the rest.
    make(&path("many"), 0, 0o755);
    let names: Vec<_> = (0..5000).map(|n| path(&format!("many/{n}"))).collect();
    names.iter().for_each(|name| file_at(name, 0, 0o600));
    let count = || {
        names
            .iter()
            .filter(|name| owner(name).unwrap().0 == UID)
            .count()
    };
    // SAFETY: this process has one thread, and the child does not return.
    let child = unsafe { libc::fork() };
    if child == 0 {
        run("NETDATA_CACHE_DIR", &path("many"));
        unsafe { libc::_exit(0) };
    }
    let start = Instant::now();
    while count() == 0 {
        assert!(start.elapsed() < Duration::from_secs(20));
    }
    // SAFETY: it is the child from above.
    unsafe {
        libc::kill(child, libc::SIGKILL);
        libc::waitpid(child, std::ptr::null_mut(), 0);
    }
    let given = count();
    assert!(given < names.len(), "it ended too early for this test");
    run("NETDATA_CACHE_DIR", &path("many"));
    assert_eq!(count(), names.len(), "{given} before the end");
    println!("ok   an interruption leaves nothing behind");

    // Each of these leads to a directory of root's that the account must not get.
    make(&path("prey"), 0, 0o700);
    make(&path("prey/inner"), 0, 0o700);
    symlink(path("new"), path("dangling")).unwrap();
    symlink(path("prey"), path("link")).unwrap();
    run("NETDATA_CACHE_DIR", &path("dangling"));
    for (name, uid, mode, is_enough) in [
        ("theirs", UID, 0o755, false),
        ("sticky", 0, 0o1777, false),
        // As /var/log on Ubuntu.
        ("writable", 0, 0o775, true),
    ] {
        make(&path(name), uid, mode);
        symlink(path("prey"), path(&format!("{name}/link"))).unwrap();
        for below in ["link", "link/inner"] {
            run("NETDATA_CACHE_DIR", &path(&format!("{name}/{below}")));
        }
        make(&path(&format!("{name}/prey")), 0, 0o700);
        make(&path(&format!("{name}/middle")), 0, 0o755);
        make(&path(&format!("{name}/middle/prey")), 0, 0o700);
        let (kept, given) = (Some((0, 0, 0o700)), Some((UID, GID, 0o700)));
        let found = run("NETDATA_CACHE_DIR", &path(&format!("{name}/middle/prey")));
        assert_eq!(found, kept, "{name}/middle");
        let found = run("NETDATA_CACHE_DIR", &path(&format!("{name}/prey")));
        assert_eq!(found, if is_enough { given } else { kept }, "{name}");
        let made = run("NETDATA_CACHE_DIR", &path(&format!("{name}/new")));
        assert_eq!(made.is_some(), is_enough, "{name}");
    }
    // The account can rename what is there.
    make(&path("shared"), 0, 0o775);
    make(&path("shared/keys"), 0, 0o700);
    for group in [GID, EXTRA_GROUP] {
        chown(path("shared"), None, Some(group)).unwrap();
        let found = run("NETDATA_LIB_DIR", &path("shared/keys"));
        assert_eq!(found, Some((0, 0, 0o700)), "the group {group}");
        assert_eq!(run("NETDATA_LIB_DIR", &path("shared/new")), None);
    }
    assert_eq!(owner(&path("prey")), Some((0, 0, 0o700)));
    assert_eq!(owner(&path("prey/inner")), Some((0, 0, 0o700)));
    assert!(!Path::new(&path("new")).exists() && !Path::new(&path("prey/new")).exists());
    println!("ok   neither links nor directories that others can change lead anywhere");
    let found = run("NETDATA_CACHE_DIR", &path("link"));
    assert_eq!(found.unwrap().0, 0, "the link itself");
    assert_eq!(owner(&path("prey")), Some((UID, GID, 0o700)));
    make(&path("real-disk"), 0, 0o755);
    symlink(path("real-disk"), path("disk")).unwrap();
    let made = run("NETDATA_CACHE_DIR", &path("disk/new"));
    assert_eq!(made, Some((UID, GID, 0o755)));
    println!("ok   a link that only root can have made does");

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

/// Lets a user write to a directory, with an access list.
fn allow(path: &str, uid: u32) {
    const NOBODY: u32 = u32::MAX;
    // The owner, this user, the group, the most that both can have, and the others.
    let entries = [
        (1, 7, NOBODY),
        (2, 7, uid),
        (4, 5, NOBODY),
        (16, 7, NOBODY),
        (32, 5, NOBODY),
    ];
    let mut list = 2u32.to_le_bytes().to_vec();
    for (kind, access, id) in entries {
        list.extend(u16::to_le_bytes(kind));
        list.extend(u16::to_le_bytes(access));
        list.extend(u32::to_le_bytes(id));
    }
    let path = std::ffi::CString::new(path).unwrap();
    let name = c"system.posix_acl_access";
    // SAFETY: both names are valid strings, and the list has this size.
    let set = unsafe {
        libc::setxattr(
            path.as_ptr(),
            name.as_ptr(),
            list.as_ptr().cast(),
            list.len(),
            0,
        )
    };
    assert_eq!(set, 0, "{}", std::io::Error::last_os_error());
}

pub fn without_chown() {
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

/// What the manager writes to its log meanwhile.
pub fn logged(run: impl FnOnce()) -> String {
    let path = format!("/tmp/log-{}", std::process::id());
    let file = File::create(&path).unwrap();
    // SAFETY: the descriptors are open, and nobody else uses the new one.
    unsafe {
        let before = libc::dup(2);
        libc::dup2(file.as_raw_fd(), 2);
        run();
        libc::dup2(before, 2);
        libc::close(before);
    }
    let text = fs::read_to_string(&path).unwrap();
    // The next one may be another user.
    fs::remove_file(path).unwrap();
    text
}

/// run-privileged.sh mounts three file systems here: `lib`, and below it `volume`, which is a part of the same one, and
/// `tmpfs`.
const TAKEN: &str = "/srv/taken";

/// The Agent's user can put anything into the directories of the Agent, and root changes owners there.
pub fn files() {
    let account = account(ACCOUNT).unwrap().0;
    let path = |name: &str| format!("{TAKEN}/{name}");
    let file = |name: &str, uid: u32, mode: u32| file_at(&path(name), uid, mode);
    let set = |variable: &str, value: &str| unsafe { std::env::set_var(variable, value) };
    set("NETDATA_LIB_DIR", &path("lib"));
    set("NETDATA_CACHE_DIR", &path("missing"));
    set("NETDATA_LOG_DIR", &path("missing"));
    set("NETDATA_RUN_DIR", &path("missing"));
    take_over_files(&account, None);
    assert!(!Path::new(&path("missing")).exists());

    for variable in [
        "NETDATA_CACHE_DIR",
        "NETDATA_LIB_DIR",
        "NETDATA_LOG_DIR",
        "NETDATA_RUN_DIR",
    ] {
        let directory = path(variable);
        make(&directory, 0, 0o755);
        file(&format!("{variable}/file"), 0, 0o600);
        set(variable, &directory);
        take_over_files(&account, None);
        for name in [variable.to_owned(), format!("{variable}/file")] {
            assert_eq!(owner(&path(&name)).unwrap().0, UID, "{name}");
        }
        set(variable, &path("missing"));
    }
    set("NETDATA_LIB_DIR", &path("lib"));
    println!("ok   in all four directories");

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

    let chain = |name: &str| {
        let levels: Vec<_> = (0..70).map(|n| path(name) + &"/d".repeat(n)).collect();
        levels.iter().for_each(|level| make(level, 0, 0o755));
        levels
    };
    let levels = chain("lib/deep");
    take_over_files(&account, None);
    assert_eq!(owner(&levels[60]).unwrap().0, UID);
    assert_eq!(owner(&levels[69]).unwrap().0, 0);
    println!("ok   the depth has a limit");

    // Each in a directory of its own, because the log names only the first.
    make(&path("names"), 0, 0o755);
    file("names/one", 0, 0o600);
    fs::hard_link(path("names/one"), path("prey/other")).unwrap();
    set("NETDATA_LIB_DIR", &path("names"));
    let log = logged(|| take_over_files(&account, None));
    let said = "left 1 files or directories in '/srv/taken/names' as they are. \
                The first is \"/srv/taken/names/one\": it has more than one name";
    assert!(log.contains(said), "{log}");
    chain("deep");
    set("NETDATA_LIB_DIR", &path("deep"));
    let log = logged(|| take_over_files(&account, None));
    assert!(
        log.contains("left 1 files") && log.contains("it is too deep"),
        "{log}"
    );
    set("NETDATA_LIB_DIR", &path("lib"));
    println!("ok   the log says what is left, and why");

    make(&path("theirs"), UID, 0o755);
    symlink(path("prey"), path("theirs/cache")).unwrap();
    make(&path("theirs/log"), 0, 0o755);
    file("theirs/log/file", 0, 0o600);
    set("NETDATA_CACHE_DIR", &path("theirs/cache"));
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
    let pairs = [
        [path("file"), path("file-link")],
        [path("dir"), path("dir-link")],
    ];
    race_of(&pairs, || {
        for _ in 0..200 {
            for name in ["file", "file-link", "dir", "dir-link"] {
                let _ = std::os::unix::fs::lchown(path(name), Some(0), Some(0));
            }
            take_over_files(account, None);
        }
    });
    let prey = format!("{TAKEN}/prey/file");
    for name in [&format!("{TAKEN}/prey"), &prey] {
        assert_eq!(owner(name).unwrap().0, 0, "{name}");
    }
    println!("ok   nor does exchanging files meanwhile");

    // The name here goes again and again, and then the file has one name.
    // Each round takes a moment, and only a few of them hit the right one.
    unsafe { libc::alarm(2 * TIME_LIMIT) };
    let done = AtomicBool::new(false);
    let mut taken = 0;
    std::thread::scope(|scope| {
        scope.spawn(|| {
            while !done.load(Ordering::Relaxed) {
                let _ = fs::hard_link(&prey, path("name"));
                let _ = fs::remove_file(path("name"));
            }
        });
        for _ in 0..1000 {
            take_over_files(account, None);
            if owner(&prey).unwrap().0 != 0 {
                taken += 1;
                chown(&prey, Some(0), Some(0)).unwrap();
            }
        }
        done.store(true, Ordering::Relaxed);
    });
    assert_eq!(taken, 0, "times");
    println!("ok   nor does taking the second name away");
}

/// Exchanges these pairs all the time while something else runs.
pub fn race_of(pairs: &[[String; 2]], run: impl FnOnce()) {
    let c_string = |name: &String| std::ffi::CString::new(name.as_str()).unwrap();
    let pairs: Vec<_> = pairs
        .iter()
        .map(|pair| pair.each_ref().map(c_string))
        .collect();
    let done = AtomicBool::new(false);
    std::thread::scope(|scope| {
        scope.spawn(|| {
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
        run();
        done.store(true, Ordering::Relaxed);
    });
}
