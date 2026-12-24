// SPDX-License-Identifier: GPL-3.0-or-later

//! netdata-installer.sh decides before a build whether nd-manager would refuse the directories of the installation. Both
//! must decide in the same way, or the installer replaces an Agent by one that nd-manager does not start.

use crate::{ACCOUNT, UID};
use nd_manager::setup::configure;
use std::fs;
use std::os::unix::fs::{PermissionsExt, chown, lchown, symlink};
use std::process::Command;

const TOP: &str = "/srv/paths";
/// run-privileged.sh puts it there.
const FUNCTIONS: &str = "/opt/t/functions.sh";

fn path(name: &str) -> String {
    format!("{TOP}/{name}")
}

fn directory(name: &str, owner: u32, mode: u32) {
    fs::create_dir_all(path(name)).unwrap();
    chown(path(name), Some(owner), Some(owner)).unwrap();
    fs::set_permissions(path(name), fs::Permissions::from_mode(mode)).unwrap();
}

fn link(name: &str, target: &str) {
    symlink(target, path(name)).unwrap();
}

/// Why nd-manager does not start a release there, unless the directory is fine and only the policy is missing.
fn refuses(path: &str) -> Option<String> {
    let error = configure(path.as_ref(), ACCOUNT).err().expect("no policy");
    (!error.contains("No such file")).then_some(error)
}

/// What the installer says: 0 if others can change it, 1 if not, 2 if it cannot tell.
fn asks_installer(path: &str) -> (Option<i32>, String) {
    let script = format!(r#". "{FUNCTIONS}"; others_can_change "$1"; echo "$? $changeable""#);
    let output = Command::new("sh")
        .args(["-c", &script, "sh", path])
        .env("NETDATA_SOURCE_DIR", "/")
        .output()
        .unwrap();
    let text = String::from_utf8(output.stdout).unwrap();
    let (code, part) = text.trim_end().split_once(' ').expect("an answer");
    (code.parse().ok(), part.into())
}

/// What the installer would give to root, although others wrote it.
fn programs_of_others() {
    let plugins = "nd/usr/libexec/netdata/plugins.d";
    let finds = || {
        let script = format!(r#". "{FUNCTIONS}"; programs_of_others"#);
        let output = Command::new("sh")
            .args(["-c", &script])
            .env("NETDATA_SOURCE_DIR", "/")
            .env("NETDATA_PREFIX", path("nd"))
            .output()
            .unwrap();
        assert!(output.stderr.is_empty());
        String::from_utf8(output.stdout).unwrap()
    };
    let file = |name: &str, owner: u32, group: u32, mode: u32| {
        let name = format!("{plugins}/{name}");
        fs::write(path(&name), "").unwrap();
        chown(path(&name), Some(owner), Some(group)).unwrap();
        fs::set_permissions(path(&name), fs::Permissions::from_mode(mode)).unwrap();
        path(&name)
    };
    // A new installation.
    assert_eq!(finds(), "");
    directory(plugins, 0, 0o755);
    directory("nd/usr/lib/netdata/conf.d", 0, 0o775);
    // As earlier versions left them.
    file("apps.plugin", 0, UID, 0o4750);
    file("netdata.conf", 0, 0, 0o664);
    link(&format!("{plugins}/link"), "apps.plugin");
    assert_eq!(finds(), "");
    for (owner, group, mode) in [(UID, 0, 0o755), (0, UID, 0o770), (0, 0, 0o757)] {
        let mine = file("mine.plugin", owner, group, mode);
        assert_eq!(finds(), format!("{mine}\n"));
        fs::remove_file(mine).unwrap();
    }
    // Anybody can add a file there.
    directory(plugins, 0, 0o1777);
    assert_eq!(finds(), format!("{}\n", path(plugins)));
    fs::remove_dir_all(TOP).unwrap();
}

pub fn paths() {
    let _ = fs::remove_dir_all(TOP);
    directory("", 0, 0o755);
    directory("mine/usr", 0, 0o755);
    directory("theirs/usr", 0, 0o755);
    directory("theirs", UID, 0o755);
    directory("last", UID, 0o755);
    directory("group/usr", 0, 0o755);
    directory("group", 0, 0o775);
    directory("other/usr", 0, 0o755);
    directory("other", 0, 0o757);
    directory("sticky/usr", 0, 0o755);
    directory("sticky", 0, 0o1777);
    directory("sticky/theirs", UID, 0o755);
    directory("setgid/usr", 0, 0o755);
    directory("setgid", 0, 0o2755);
    directory("with space/usr", 0, 0o755);
    fs::write(path("file"), "").unwrap();
    fs::set_permissions(path("file"), fs::Permissions::from_mode(0o1666)).unwrap();
    link("to-mine", "mine");
    link("to-theirs", "/srv/paths/theirs");
    link("theirs/to-mine", "../mine");
    link("last/to-mine", "/srv/paths/mine");
    link("sticky/to-mine", "../mine");
    link("sticky/link-of-theirs", "../mine");
    lchown(path("sticky/link-of-theirs"), Some(UID), Some(UID)).unwrap();
    link("to-link", "last/to-mine/usr");
    link("back", "theirs/../mine");
    link("loop", "loop");
    link("chain-0", "mine");
    for n in 1..=40 {
        link(&format!("chain-{n}"), &format!("chain-{}", n - 1));
    }

    // Which part decides, or nothing if only root can change it.
    let cases = [
        ("mine/usr", None),
        ("mine//./usr/../usr/", None),
        ("mine/usr/../../../../srv/paths/mine", None),
        ("../../../../srv/paths/mine", None),
        ("with space/usr", None),
        ("theirs/usr", Some("theirs")),
        ("last", Some("last")),
        ("theirs/../mine", Some("theirs")),
        ("group/usr", Some("group")),
        ("other/usr", Some("other")),
        ("sticky/usr", None),
        ("sticky/theirs", Some("sticky/theirs")),
        ("setgid/usr", None),
        // Sticky means nothing for a file.
        ("file", Some("file")),
        ("to-mine/usr", None),
        ("to-theirs/usr", Some("theirs")),
        // Root owns the link and what it leads to, but not the directory with the link.
        ("theirs/to-mine/usr", Some("theirs")),
        ("last/to-mine", Some("last")),
        ("to-link", Some("last")),
        ("back/usr", Some("theirs")),
        ("sticky/to-mine/usr", None),
        ("sticky/link-of-theirs/usr", Some("sticky/link-of-theirs")),
        ("chain-39/usr", None),
        ("chain-40/usr", Some("chain-0")),
        ("loop", Some("loop")),
    ];
    for (name, expected) in cases {
        let refused = refuses(&path(name));
        let (code, part) = asks_installer(&path(name));
        assert_eq!(refused.is_some(), expected.is_some(), "{name}: {refused:?}");
        let by_others =
            refused.is_none_or(|e| e.contains("can be changed by users other than root"));
        let answer = match expected {
            None => 1,
            Some(_) if by_others => 0,
            // Too many links.
            Some(_) => 2,
        };
        assert_eq!(code, Some(answer), "{name}: {part}");
        if let Some(expected) = expected {
            assert_eq!(part, path(expected), "{name}");
        }
    }
    // The installer makes it as root.
    assert_eq!(asks_installer(&path("mine/new/usr")).0, Some(1));
    assert_eq!(asks_installer(&path("theirs/new/usr")).0, Some(0));
    // Unless others can be first.
    let answer = asks_installer(&path("sticky/new/usr"));
    assert_eq!(answer, (Some(0), path("sticky")));
    fs::remove_dir_all(TOP).unwrap();
    programs_of_others();
    println!(
        "ok   the installer refuses the directories that nd-manager refuses: {} cases",
        cases.len()
    );
}
