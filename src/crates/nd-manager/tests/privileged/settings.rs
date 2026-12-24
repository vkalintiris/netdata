// SPDX-License-Identifier: GPL-3.0-or-later

//! The settings that the Agent must be able to read, in the /etc/netdata of a container.

use crate::state::{file_at, logged, make, owner, race_of, without_chown};
use crate::{ACCOUNT, EXTRA_GROUP, GID, UID};
use nd_manager::launcher::Account;
use nd_manager::settings::{directories, settle};
use nd_manager::setup::account;
use nd_manager::state::take_over_files;
use std::fs;
use std::os::unix::fs::{chown, symlink};
use std::time::{Duration, Instant};

const ETC: &str = "/etc/netdata";
const CONF: &str = "/etc/netdata/netdata.conf";
const STREAM: &str = "/etc/netdata/stream.conf";
const TOP: &str = "/srv/settings";
/// Of nobody here.
const OTHERS: u32 = 9;

type Owner = Option<(u32, u32, u32)>;

struct Test {
    account: Account,
}

impl Test {
    /// Without arguments for the Agent.
    fn settle(&self) -> Result<(), String> {
        settle(&[], &self.account)
    }

    fn with(&self, file: &str) -> Result<(), String> {
        settle(&["-D".into(), "-c".into(), file.into()], &self.account)
    }

    /// The Agent must not start, and nothing may change.
    fn refuses(&self, args: &[&str], reason: &str, paths: &[&str]) {
        let before: Vec<Owner> = paths.iter().map(|path| owner(path)).collect();
        let args: Vec<String> = args.iter().map(|arg| arg.to_string()).collect();
        let error = settle(&args, &self.account).expect_err(reason);
        assert!(
            error.contains(reason) && error.contains("The Agent does not start"),
            "{reason}: {error}"
        );
        let after: Vec<Owner> = paths.iter().map(|path| owner(path)).collect();
        assert_eq!(before, after, "{paths:?}");
    }
}

fn etc(mode: u32) {
    let _ = fs::remove_dir_all(ETC);
    make(ETC, 0, mode);
}

pub fn settings() {
    let test = Test {
        account: account(ACCOUNT).unwrap().0,
    };
    let path = |name: &str| format!("{TOP}/{name}");
    make(TOP, 0, 0o755);

    let _ = fs::remove_dir_all(ETC);
    assert_eq!(test.settle(), Ok(()));
    etc(0o755);
    assert_eq!(test.settle(), Ok(()));
    file_at(CONF, 0, 0o644);
    file_at(STREAM, OTHERS, 0o604);
    assert_eq!(test.settle(), Ok(()));
    assert_eq!(owner(ETC), Some((0, 0, 0o755)));
    assert_eq!(owner(CONF), Some((0, 0, 0o644)));
    assert_eq!(owner(STREAM), Some((OTHERS, OTHERS, 0o604)));
    chown(CONF, Some(0), Some(EXTRA_GROUP)).unwrap();
    fs::set_permissions(CONF, std::os::unix::fs::PermissionsExt::from_mode(0o640)).unwrap();
    assert_eq!(test.settle(), Ok(()));
    assert_eq!(owner(CONF), Some((0, EXTRA_GROUP, 0o640)));
    println!("ok   settings that the Agent can read stay as they are");

    for (mode, wanted) in [(0o600, 0o640), (0o660, 0o640), (0o400, 0o440), (0, 0o040)] {
        etc(0o755);
        for file in [CONF, STREAM] {
            file_at(file, 0, mode);
        }
        assert_eq!(test.settle(), Ok(()));
        for file in [CONF, STREAM] {
            assert_eq!(owner(file), Some((0, GID, wanted)), "{file} {mode:o}");
        }
        assert_eq!(owner(ETC), Some((0, 0, 0o755)));
    }
    println!("ok   the group of the Agent may read what only root could, and no more");

    etc(0o700);
    file_at(CONF, 0, 0o600);
    file_at(&format!("{ETC}/other"), 0, 0o600);
    assert_eq!(test.settle(), Ok(()));
    assert_eq!(owner(ETC), Some((0, GID, 0o750)));
    assert_eq!(owner(CONF), Some((0, GID, 0o640)));
    let other = owner(&format!("{ETC}/other"));
    assert_eq!(other, Some((0, 0, 0o600)));
    println!("ok   so may it enter the directory, but other files in it stay as they are");

    etc(0o755);
    file_at(STREAM, 0, 0o600);
    chown(STREAM, None, Some(OTHERS)).unwrap();
    assert_eq!(test.settle(), Ok(()));
    assert_eq!(owner(STREAM), Some((0, GID, 0o640)));
    for mode in [0o640, 0o610] {
        file_at(STREAM, 0, mode);
        chown(STREAM, None, Some(OTHERS)).unwrap();
        test.refuses(&[], "the group with the number 9 has access", &[STREAM]);
    }
    println!("ok   no other group loses its access");

    for (uid, mode, group, wanted) in [
        (0, 0o755, 0, 0o755),
        (OTHERS, 0o755, OTHERS, 0o755),
        (OTHERS, 0o700, GID, 0o750),
    ] {
        etc(mode);
        chown(ETC, Some(uid), Some(uid)).unwrap();
        for file in [CONF, STREAM] {
            file_at(file, OTHERS, 0o600);
        }
        assert_eq!(test.settle(), Ok(()));
        assert_eq!(owner(ETC), Some((uid, group, wanted)));
        for file in [CONF, STREAM] {
            assert_eq!(owner(file), Some((OTHERS, GID, 0o640)), "{uid} {mode:o}");
        }
    }
    println!("ok   nor does it matter which user has the files, if only that one controls them");

    let below = path("theirs/below");
    let conf = format!("{below}/my.conf");
    for (above, uid, file) in [
        (OTHERS, 0, 0),
        (OTHERS, 0, OTHERS),
        (OTHERS, UID, UID),
        (UID, OTHERS, OTHERS),
    ] {
        let _ = fs::remove_dir_all(path("theirs"));
        make(&path("theirs"), above, 0o755);
        make(&below, uid, 0o755);
        file_at(&conf, file, 0);
        let reason = "users other than root, or than its owner";
        test.refuses(&["-c", &conf], reason, &[&below, &conf]);
    }
    for (above, file) in [(OTHERS, 0), (OTHERS, UID), (UID, 0), (UID, OTHERS)] {
        etc(0o755);
        chown(ETC, Some(above), Some(above)).unwrap();
        file_at(CONF, file, 0);
        test.refuses(&[], "can change a directory above it", &[ETC, CONF]);
    }
    println!("ok   but a user cannot have the Agent read what belongs to somebody else");

    etc(0o755);
    make(&path("prey"), 0, 0o755);
    file_at(&path("prey/file"), 0, 0o600);
    let prey = path("prey/file");
    symlink(&prey, STREAM).unwrap();
    test.refuses(&[], "it is a link", &[&prey]);
    fs::remove_file(STREAM).unwrap();
    fs::hard_link(&prey, STREAM).unwrap();
    test.refuses(&[], "more than one name", &[&prey]);
    fs::remove_file(STREAM).unwrap();
    // As Kubernetes does it.
    make(&format!("{ETC}/..1"), 0, 0o755);
    file_at(&format!("{ETC}/..1/stream.conf"), 0, 0o644);
    symlink("..1", format!("{ETC}/..data")).unwrap();
    symlink("..data/stream.conf", STREAM).unwrap();
    assert_eq!(test.settle(), Ok(()));
    fs::set_permissions(ETC, std::os::unix::fs::PermissionsExt::from_mode(0o700)).unwrap();
    assert_eq!(test.settle(), Ok(()));
    assert_eq!(owner(ETC), Some((0, GID, 0o750)));
    println!("ok   links are used, and lead to no change");

    for (uid, mode) in [
        (OTHERS, 0o775),
        (OTHERS, 0o757),
        (0, 0o775),
        (0, 0o757),
        (0, 0o1777),
    ] {
        etc(mode);
        chown(ETC, Some(uid), None).unwrap();
        file_at(CONF, uid, 0o600);
        test.refuses(&[], "users other than root", &[ETC, CONF]);
    }
    let _ = fs::remove_dir_all(ETC);
    make(&path("real"), 0, 0o755);
    file_at(&path("real/netdata.conf"), 0, 0o600);
    symlink(path("real"), ETC).unwrap();
    test.refuses(
        &[],
        "is a link, or no directory",
        &[&path("real/netdata.conf")],
    );
    fs::remove_file(ETC).unwrap();
    println!("ok   nothing changes where anybody else could have put it");

    etc(0o755);
    file_at(CONF, 0, 0o600);
    limit_by_access_list(CONF);
    test.refuses(&[], "an access list", &[CONF]);
    println!("ok   nor does an access list");

    etc(0o755);
    file_at(CONF, 0, 0o600);
    make(&path("own"), 0, 0o755);
    file_at(&path("own/my.conf"), 0, 0o600);
    assert_eq!(test.with(&path("own/my.conf")), Ok(()));
    assert_eq!(owner(&path("own/my.conf")), Some((0, GID, 0o640)));
    assert_eq!(owner(CONF), Some((0, 0, 0o600)), "it is not read then");
    make(&path("home"), 0, 0o700);
    file_at(&path("home/my.conf"), 0, 0o600);
    let (home, file) = (path("home"), path("home/my.conf"));
    let error = test.with(&file).unwrap_err();
    assert!(error.contains("a directory above it"), "{error}");
    assert_eq!(owner(&home), Some((0, 0, 0o700)));
    println!("ok   the file of the arguments counts, but its directory stays closed");

    for section in ["[directories]\nconfig", "[global]\nconfig directory"] {
        etc(0o755);
        file_at(CONF, 0, 0o644);
        fs::write(CONF, format!("{section} = {}\n", path("named/"))).unwrap();
        let _ = fs::remove_dir_all(path("named"));
        make(&path("named"), 0, 0o755);
        let stream = path("named/stream.conf");
        file_at(&stream, 0, 0o644);
        assert_eq!(test.settle(), Ok(()));
        file_at(&stream, 0, 0o600);
        test.refuses(&[], "only 'netdata.conf' names its directory", &[&stream]);
        // SAFETY: there is one thread.
        unsafe { std::env::set_var("NETDATA_USER_CONFIG_DIR", path("named")) };
        assert_eq!(test.settle(), Ok(()));
        assert_eq!(owner(&stream), Some((0, GID, 0o640)));
        // SAFETY: as before.
        unsafe { std::env::remove_var("NETDATA_USER_CONFIG_DIR") };
    }
    println!("ok   the settings can name another directory");

    named_directories(&test.account);

    // run-privileged.sh mounts it read-only.
    let locked = "/srv/locked/netdata.conf";
    assert_eq!(owner(locked), Some((0, 0, 0o600)));
    test.refuses(&["-c", locked], "Read-only file system", &[locked]);
    println!("ok   what cannot be changed is an error");

    let start = Instant::now();
    etc(0o755);
    let pipe = std::ffi::CString::new(CONF).unwrap();
    // SAFETY: the path is a valid string.
    assert_eq!(unsafe { libc::mkfifo(pipe.as_ptr(), 0o644) }, 0);
    assert_eq!(test.settle(), Ok(()));
    fs::remove_file(CONF).unwrap();
    symlink("/dev/zero", CONF).unwrap();
    assert_eq!(test.settle(), Ok(()));
    fs::remove_file(CONF).unwrap();
    make(CONF, 0, 0o755);
    assert_eq!(test.settle(), Ok(()));
    assert!(start.elapsed() < Duration::from_secs(5));
    println!("ok   it does not wait for something else that has the name");

    // Another process of that user must not learn or stop anything.
    make(&path("race"), UID, 0o755);
    let (file, link) = (path("race/my.conf"), path("race/link"));
    file_at(&file, UID, 0o600);
    symlink(&prey, &link).unwrap();
    race_of(&[[file.clone(), link]], || {
        for _ in 0..300 {
            let _ = test.with(&file);
        }
    });
    assert_eq!(owner(&prey), Some((0, 0, 0o600)));
    println!("ok   nor does exchanging files meanwhile change others");

    etc(0o755);
    file_at(CONF, 0, 0o600);
    without_chown();
    test.refuses(&[], "nd-manager cannot change it", &[CONF]);
    // SAFETY: it has no preconditions.
    assert_eq!(unsafe { libc::setresuid(UID, UID, UID) }, 0);
    let log = logged(|| assert_eq!(test.settle(), Ok(())));
    assert!(
        log.contains("nd-manager is not root") && log.contains("The Agent ignores the settings"),
        "{log}"
    );
    println!("ok   without the privileges for it, too, and without root it only warns");
}

/// The Agent uses them, so nd-manager makes them for its user.
fn named_directories(account: &Account) {
    let (cache, lib, log) = ("/data/cache", "/data/lib", "/data/log");
    let text = format!(
        "[directories]\n cache = {cache}\n lib = relative\n[global]\n log directory = {log}\n lib directory = {lib}\n"
    );
    let named = |args: &[String]| {
        let named = directories(args, account);
        named.into_values().collect::<Vec<_>>()
    };
    etc(0o755);
    assert!(named(&[]).is_empty());
    file_at(CONF, 0, 0o640);
    fs::write(CONF, text.replace("relative", "")).unwrap();
    assert_eq!(named(&[]), [cache, lib, log]);
    fs::write(CONF, &text).unwrap();
    assert_eq!(named(&[]), [cache, log], "a path that is not absolute");
    let own = format!("{TOP}/own.conf");
    file_at(&own, 0, 0o644);
    fs::write(
        &own,
        "[directories]\n cache = /data/own\n lib = /var/lib/netdata\n",
    )
    .unwrap();
    assert_eq!(named(&["-c".into(), own]), ["/data/own"]);

    // As with /var/log. A migration does no more there than each start.
    make("/data", 0, 0o755);
    make(log, 0, 0o755);
    make(&format!("{log}/audit"), 0, 0o700);
    let logs = ["error.log", "audit/audit.log"].map(|name| format!("{log}/{name}"));
    logs.iter().for_each(|name| file_at(name, 0, 0o600));
    take_over_files(account, None);
    assert_eq!(logs.map(|name| owner(&name).unwrap().0), [UID, 0]);
    println!("ok   what is below a directory that the settings name stays");

    // Whoever can change the file would get any directory.
    type Change = fn();
    let changes: [Change; 4] = [
        || chown(CONF, Some(UID), None).unwrap(),
        || set_mode(CONF, 0o660),
        || set_mode(ETC, 0o775),
        || chown(ETC, Some(OTHERS), None).unwrap(),
    ];
    for (number, change) in changes.iter().enumerate() {
        etc(0o755);
        file_at(CONF, 0, 0o640);
        fs::write(CONF, &text).unwrap();
        change();
        let log = logged(|| assert!(named(&[]).is_empty(), "{number}"));
        assert!(
            log.contains("does not give '/data/cache'") && log.contains("other than root"),
            "{number}: {log}"
        );
    }
    println!("ok   directories that the settings name count if only root can have written that");
}

fn set_mode(path: &str, mode: u32) {
    fs::set_permissions(path, std::os::unix::fs::PermissionsExt::from_mode(mode)).unwrap();
}

/// Lets user 9 read, but the mask, which shows as the bits of the group, takes that away again.
fn limit_by_access_list(path: &str) {
    const NONE: u32 = u32::MAX;
    let entries = [
        (1u16, 6u16, NONE),
        (2, 4, OTHERS),
        (4, 0, NONE),
        (0x10, 0, NONE),
        (0x20, 0, NONE),
    ];
    let mut list = 2u32.to_le_bytes().to_vec();
    for (tag, bits, id) in entries {
        list.extend(tag.to_le_bytes());
        list.extend(bits.to_le_bytes());
        list.extend(id.to_le_bytes());
    }
    let file = std::ffi::CString::new(path).unwrap();
    let name = c"system.posix_acl_access";
    // SAFETY: the strings and the list are valid.
    let set = unsafe {
        libc::setxattr(
            file.as_ptr(),
            name.as_ptr(),
            list.as_ptr().cast(),
            list.len(),
            0,
        )
    };
    assert_eq!(set, 0, "{}", std::io::Error::last_os_error());
    assert_eq!(owner(path), Some((0, 0, 0o600)));
}
