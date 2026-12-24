// SPDX-License-Identifier: GPL-3.0-or-later

//! What the commands do and refuse, most of it without a service.

use super::registry::{Registry, configure_nowhere};
use super::releases::{layout, tar};
use super::system::*;
use super::{HOME, Test};
use nd_release::Store;
use serde_json::{Value, json};
use std::ffi::CString;
use std::fs;
use std::os::unix::fs::{PermissionsExt, chown, symlink};
use std::path::{Path, PathBuf};
use std::process::Command;

pub const TESTS: &[Test] = &[
    ("nothing_is_installed", nothing_is_installed),
    ("every_user_sees_the_status", every_user_sees_the_status),
    ("files_have_a_signature", files_have_a_signature),
    ("a_first_installation_detects", a_first_installation_detects),
    ("old_releases_need_a_word", old_releases_need_a_word),
    ("major_versions_need_a_word", major_versions_need_a_word),
    ("channels_do_not_mix", channels_do_not_mix),
    ("policies_are_checked", policies_are_checked),
    ("an_old_package_is_told", an_old_package_is_told),
    ("components_come_and_go", components_come_and_go),
    ("a_missing_library_is_told", a_missing_library_is_told),
    ("a_list_of_components_rules", a_list_of_components_rules),
    (
        "a_new_system_takes_an_old_list",
        a_new_system_takes_an_old_list,
    ),
    (
        "one_of_several_choices_returns",
        one_of_several_choices_returns,
    ),
    (
        "a_lost_choice_does_not_go_back",
        a_lost_choice_does_not_go_back,
    ),
    (
        "a_lost_choice_is_no_new_system",
        a_lost_choice_is_no_new_system,
    ),
    ("losses_and_news_are_told", losses_and_news_are_told),
    ("a_rollback_returns_and_holds", a_rollback_returns_and_holds),
    ("rollbacks_have_limits", rollbacks_have_limits),
    ("configurations_are_checked", configurations_are_checked),
    ("two_commands_at_once", two_commands_at_once),
    ("changed_files_are_found", changed_files_are_found),
    ("damage_is_repaired", damage_is_repaired),
    ("others_cannot_lead_root", others_cannot_lead_root),
    ("a_full_disk_changes_nothing", a_full_disk_changes_nothing),
    ("special_noexec", special_noexec),
];

fn configure(text: &str) {
    fs::create_dir_all(CONFIG).unwrap();
    fs::write(Path::new(CONFIG).join("config.yaml"), text).unwrap();
}

fn names(value: &Value) -> Vec<&str> {
    let names = value.as_array().unwrap().iter();
    names.map(|n| n.as_str().unwrap()).collect()
}

fn nothing_is_installed() {
    nd(&["status"]).is(
        0,
        &[
            "nothing is installed",
            "the service does not run",
            "v2.14.0",
        ],
    );
    nd_as(NOBODY, &["status"]).is(0, &["nothing is installed"]);
    assert!(!Path::new(RUN).exists(), "status changed something");
    configure_nowhere();
    for command in ["update", "check"] {
        nd(&[command]).is(1, &["registry.invalid", "--from PATH"]);
    }
    nd(&["status"]).is(
        0,
        &["Last look", "failed 2 times: no source", "registry.invalid"],
    );
    nd(&["upgrade"]).is(2, &["no command 'upgrade'", "help"]);
    nd(&["help"]).is(0, &["Exit codes:"]);
    nd(&["verify"]).is(1, &["no release is installed"]);
    nd(&["add", "gpu"]).is(3, &["no release is installed", "update"]);
    nd(&["rollback"]).is(3, &["no earlier release", "none"]);
    nd(&["repair"]).is(1, &["no release is installed"]);
    for command in [&["verify"][..], &["repair"], &["rollback"], &["add", "x"]] {
        nd_as(NOBODY, command).is(1, &["only root"]);
    }
    nd(&["update", "--from", "/nowhere"]).is(1, &["/nowhere"]);
}

fn files_have_a_signature() {
    let verify = |file: &Path, signature: &Path| {
        let names = [file, signature].map(|path| path.to_str().unwrap());
        nd(&["verify-file", names[0], names[1]])
    };
    let (file, signature) = (home("manifest"), home("manifest.sig"));
    assert_eq!(verify(&file, &signature).is(0, &[]).text, "");
    verify(&file, &home("manifest.other")).is(3, &["is not a key of Netdata"]);
    verify(&signature, &signature).is(3, &["does not match"]);
    let own = Path::new(STATE);
    let changed = own.join("changed");
    fs::write(&changed, [fs::read(&file).unwrap(), b"x".to_vec()].concat()).unwrap();
    verify(&changed, &signature).is(3, &["changed: the signature does not match"]);
    // What an interrupted download, or a page that says "not found", leaves.
    for text in ["", "<html>"] {
        fs::write(own.join("bad.sig"), text).unwrap();
        verify(&file, &own.join("bad.sig")).is(3, &["not a single binary"]);
    }
    verify(&file, &own.join("none")).is(1, &["none does not exist"]);
    verify(&own.join("none"), &signature).is(1, &["none does not exist"]);
    symlink(&file, own.join("link")).unwrap();
    verify(&own.join("link"), &signature).is(1, &["link"]);
    nd(&["verify-file", "x"]).is(2, &["needs a file and its signature"]);
}

fn every_user_sees_the_status() {
    update("r1").is(0, &[]);
    update("dies").is(0, &["does not run"]);
    let mut service = Service::start();
    wait_for("the return", || status()["returned"].is_object());
    runs("v2.14.0");
    let seconds = |mut status: Value| {
        status["running"]["seconds"] = json!(0);
        status
    };
    let mine = seconds(status());
    let other = nd_as(NOBODY, &["status", "--json"]).is(0, &[]);
    let other = seconds(serde_json::from_str(&other.text).unwrap());
    assert_eq!(mine, other);
    assert_eq!(mine["returned"]["from"], "v2.14.1");
    assert_eq!(mine["held"]["version"], "v2.14.1");
    assert_eq!(mine["problems"], json!([]));
    nd_as(NOBODY, &["status"]).is(0, &["Returned", "from v2.14.1", "exit code 3", "Held back"]);
    assert!(service.is_running());

    // What a dead service left behind is not the truth.
    drop(service);
    nd(&["status"]).is(0, &["the service does not run"]);
    assert!(Path::new(RUN).join("status.json").exists());
}

fn a_first_installation_detects() {
    let output = update("r1").is(0, &["Not installed: gpu (the gpu of the test)", "manual"]);
    assert!(
        output.text.contains("Components: agent, apps\n"),
        "{}",
        output.text
    );
    let first = status();
    assert_eq!(names(&first["components"]["installed"]), ["agent", "apps"]);
    assert_eq!(names(&first["components"]["available"]), ["gpu", "manual"]);

    reset();
    fs::write(home("gpu"), "").unwrap();
    update("r1").is(0, &["Components: agent, apps, gpu"]);
    // It was detected once. That the hardware is gone changes nothing.
    fs::remove_file(home("gpu")).unwrap();
    nd(&["update", "--from", &tar("r2")]).is(0, &[]);
    assert_eq!(
        names(&status()["components"]["installed"]),
        ["agent", "apps", "gpu"]
    );
}

fn old_releases_need_a_word() {
    fs::write(home("version"), "v2.14.1").unwrap();
    update("r1").is(3, &["older than this package", "rollback v2.14.0 --from"]);
    assert_eq!(active(), "");
    nd(&["rollback", "v2.14.1", "--from", &layout("r1")]).is(3, &["this is release v2.14.0"]);
    nd(&["rollback", "v2.14.0", "--from", &layout("r1")]).is(0, &["v2.14.0 is active"]);
    update("r2").is(0, &[]);
    update("r1").is(3, &["rollback v2.14.0 --from PATH"]);
    assert_eq!(active(), "v2.14.1");
    // The same one again is nothing to do.
    update("r2").is(0, &["already active"]);
}

fn major_versions_need_a_word() {
    update("r1").is(0, &[]);
    update("major").is(3, &["new major version", "--accept-major"]);
    assert_eq!(active(), "v2.14.0");
    nd(&["update", "--accept-major", "--from", &layout("major")]).is(0, &[]);
    assert_eq!(active(), "v3.0.0");
    // And a first one needs none.
    reset();
    update("major").is(0, &[]);
}

fn channels_do_not_mix() {
    update("nightly").is(3, &["channel", "config.yaml"]);
    configure("channel: nightly\n");
    // For the package, a nightly build after its version is newer.
    update("nightly").is(0, &[]);
    assert_eq!(status()["channel"], "nightly");
    update("r1").is(3, &["channel"]);
}

fn policies_are_checked() {
    update("r1").is(0, &[]);
    update("strange").is(3, &["cannot use the policy", "wings", "package manager"]);
    update("faulty").is(3, &["faulty", "not activated"]);
    assert_eq!(active(), "v2.14.0");
    nd(&["verify"]).is(0, &["as they were installed"]);
}

fn an_old_package_is_told() {
    update("r1").is(0, &[]);
    update("later").is(3, &["v2.14.3"]);
    assert_eq!(active(), "v2.14.0");
    fs::write(home("version"), "v2.14.3").unwrap();
    update("later").is(0, &[]);
    // Somebody put the older package back.
    fs::write(home("version"), "v2.14.0").unwrap();
    let problems = nd(&["status"]).is(0, &["v2.14.3"]);
    assert!(problems.text.contains("Package"), "{}", problems.text);
    let _service = Service::with("v2.14.3");
}

fn components_come_and_go() {
    configure_nowhere();
    update("r1").is(0, &[]);
    nd(&["remove", "agent"]).is(3, &["every system needs 'agent'"]);
    nd(&["remove", "gpu"]).is(1, &["'gpu' is not installed", "agent, apps"]);
    nd(&["remove", "wings"]).is(1, &["'wings' is not installed"]);
    nd(&["add", "wings"]).is(1, &["wings", "It has: agent, apps, gpu, manual"]);
    nd(&["add", "gpu"]).is(1, &["Adds: gpu", "registry.invalid", "--from PATH"]);
    nd(&["add", "apps"]).is(0, &["already active"]);

    nd(&["add", "manual", "--from", &layout("r1")]).is(0, &["Adds: manual"]);
    nd(&["remove", "apps"]).is(0, &["'apps' stays", "manual", "already active"]);
    nd(&["remove", "manual"]).is(0, &["Goes away: apps, manual"]);
    assert_eq!(names(&status()["components"]["installed"]), ["agent"]);
    assert_eq!(names(&status()["components"]["declined"]), ["apps"]);
    // The archive is still there.
    nd(&["add", "apps"]).is(0, &["Adds: apps"]);
    nd(&["remove", "apps"]).is(0, &[]);
    // A declined default stays away.
    update("r2").is(0, &[]);
    assert_eq!(names(&status()["components"]["installed"]), ["agent"]);
}

fn a_missing_library_is_told() {
    let loader = |script: &str| {
        fs::write(home("loader"), format!("#!/bin/sh\n{script}\n")).unwrap();
        fs::set_permissions(home("loader"), PermissionsExt::from_mode(0o755)).unwrap();
    };
    let _service = Service::start();
    let output = update("linked").is(0, &["Not installed: linked"]);
    assert!(!output.text.contains("does not work"), "{}", output.text);
    let output = nd(&["add", "linked", "--from", &layout("linked")])
        .is(0, &["'linked' does not work", "needs glibc"]);
    assert!(output.text.contains("linked.plugin"), "{}", output.text);
    runs("v2.14.1");
    assert_eq!(status()["problems"].as_array().unwrap().len(), 1);

    loader(
        "echo \"$2: error while loading shared libraries: libodbc.so.2: x: No such file or directory\" >&2; exit 127",
    );
    nd(&["add", "linked"]).is(0, &["already active", "libodbc.so.2", "'unixODBC'"]);
    nd_as(NOBODY, &["status"]).is(0, &["Problem", "libodbc.so.2"]);
    loader("exit 0");
    assert_eq!(status()["problems"], json!([]));
    fs::remove_file(home("loader")).unwrap();
}

fn a_list_of_components_rules() {
    configure("components: [gpu, wings]\n");
    update("r1").is(1, &["wings", "It has: agent"]);
    assert_eq!(active(), "");
    configure("components: [gpu]\n");
    update("r1").is(0, &["Components: agent, gpu"]);
    for command in ["add", "remove"] {
        nd(&[command, "gpu"]).is(3, &["config.yaml lists the components"]);
    }
    configure("components: [manual]\n");
    update("r1").is(0, &["Goes away: gpu"]);
    assert_eq!(
        names(&status()["components"]["installed"]),
        ["agent", "apps", "manual"]
    );
    assert_eq!(status()["components_fixed"], true);
}

/// It was written for a release that had other components.
fn a_new_system_takes_an_old_list() {
    let new = ["Goes away: 'apps' has ended", "correct the list"];
    let installed = || status()["components"]["installed"].clone();
    configure("components: [apps, manual]\n");
    update("r1").is(0, &[]);
    update("others").is(0, &new);
    let updated = installed();
    reset();
    configure("components: [apps, manual]\n");
    let first = update("others").is(0, &new);
    // Everything is new, so that says nothing.
    assert!(!first.text.contains("New, "), "{}", first.text);
    assert_eq!(installed(), updated);

    reset();
    configure("components: [apps]\n");
    nd(&["rollback", "v2.14.1", "--from", &layout("others")]).is(0, &new);
    assert_eq!(names(&installed()), ["agent"]);

    // It has another name now.
    reset();
    configure("components: [apps]\n");
    update("renamed").is(0, &["correct the list"]);
    assert_eq!(names(&installed()), ["agent", "renamed"]);

    // For another platform.
    reset();
    configure("components: [elsewhere, manual]\n");
    update("others").is(0, &["Goes away: ", "'elsewhere'"]);
    assert_eq!(names(&installed()), ["agent", "manual"]);

    // What was split off is told, and only the list decides. On a new system it is one of those that are not installed.
    let parted = ["agent", "apps"];
    reset();
    configure("components: [apps]\n");
    update("parted").is(0, &["Not installed: part"]);
    assert_eq!(names(&installed()), parted);
    reset();
    configure("components: [apps]\n");
    update("r1").is(0, &[]);
    update("parted").is(0, &["New, not installed: part"]);
    assert_eq!(names(&installed()), parted);
}

fn one_of_several_choices_returns() {
    configure_nowhere();
    let version = ["v2.14.0"];
    for with_apps in [false, true] {
        reset();
        update("r1").is(0, &[]);
        nd(&["remove", "apps"]).is(0, &[]);
        update("r2").is(0, &[]);
        if with_apps {
            nd(&["add", "apps", "--from", &layout("r2")]).is(0, &[]);
        }
        update("r3").is(0, &[]);
        let choices = installed();
        assert_eq!(choices.iter().filter(|v| **v == version[0]).count(), 2);
        // Both are in the store, so it needs no source.
        nd(&["rollback", version[0]]).is(0, &["v2.14.0 is active"]);
        let components = status()["components"]["installed"].clone();
        assert_eq!(names(&components).contains(&"apps"), with_apps);
    }
}

fn a_lost_choice_does_not_go_back() {
    for name in ["r1", "r3"] {
        update(name).is(0, &[]);
    }
    let store = Path::new(STATE).join("store");
    fs::remove_file(store.join("current")).unwrap();
    fs::write(store.join("state.json"), "{").unwrap();
    nd(&["repair"]).is(1, &["nobody can tell"]);
    update("r2").is(3, &["older than v2.14.2", "rollback VERSION"]);
    assert_eq!(active(), "");
    update("r3").is(0, &[]);
}

/// Neither does it bring a new major version that nobody wanted.
fn a_lost_choice_is_no_new_system() {
    let _registry = Registry::with("major");
    update("r1").is(0, &[]);
    let store = Path::new(STATE).join("store");
    fs::remove_file(store.join("current")).unwrap();
    fs::write(store.join("state.json"), "{").unwrap();
    nd(&["repair"]).is(1, &["nobody can tell"]);
    nd(&["update", "--unattended"]).is(0, &["new major version", "--accept-major"]);
    assert_eq!(status()["waits"]["reason"], "major");
    nd(&["update"]).is(3, &["--accept-major"]);
    assert_eq!(active(), "");
    nd(&["update", "--accept-major"]).is(0, &["v3.0.0 is active"]);
}

fn losses_and_news_are_told() {
    update("r1").is(0, &[]);
    update("others").is(0, &["Goes away: ", "apps", "New, not installed: fresh"]);
    let components = status()["components"].clone();
    assert_eq!(names(&components["installed"]), ["agent"]);
    assert_eq!(names(&components["new"]), ["fresh"]);
    nd(&["add", "fresh", "--from", &layout("others")]).is(0, &[]);
    assert_eq!(names(&status()["components"]["new"]), [""; 0]);
}

fn a_rollback_returns_and_holds() {
    update("r1").is(0, &[]);
    update("r2").is(0, &[]);
    nd(&["remove", "apps"]).is(0, &[]);
    // To the version before, with its components.
    nd(&["rollback"]).is(0, &["Comes back: apps", "v2.14.0 is active"]);
    assert_eq!(status()["held"]["version"], "v2.14.1");
    update("r2").is(
        3,
        &[
            "held back",
            "an administrator returned from it",
            "--accept-held",
        ],
    );
    // A newer one, also of the same version, is not held.
    update("repaired").is(0, &[]);
    nd(&["rollback", "v2.14.0"]).is(0, &[]);
    nd(&["update", "--accept-held", "--from", &layout("repaired")]).is(0, &[]);
    assert_eq!(active(), "v2.14.1");
    // It is the active one now, so nothing is held back.
    assert_eq!(status()["held"], Value::Null);
}

fn rollbacks_have_limits() {
    configure_nowhere();
    update("r1").is(0, &[]);
    nd(&["rollback"]).is(3, &["no earlier release", "Installed: v2.14.0"]);
    nd(&["rollback", "v2.13.0"]).is(
        1,
        &["not on this system", "registry.invalid", "--from PATH"],
    );
    nd(&["rollback", "--from", &layout("old")]).is(2, &["name the version"]);
    nd(&["rollback", "v2.14.1", "--from", &layout("r2")]).is(3, &["that is an update"]);
    update("floor").is(0, &[]);
    nd(&["rollback", "v2.14.0"]).is(3, &["v2.14.1"]);
    nd(&["rollback"]).is(3, &[]);
    nd(&["rollback", "v2.13.0", "--from", &layout("old")]).is(3, &["v2.14.1", "Stay on"]);
    assert_eq!(active(), "v2.14.2");
    nd(&["rollback", "v2.14.1", "--from", &layout("r2")]).is(0, &[]);
    assert_eq!(active(), "v2.14.1");
}

fn configurations_are_checked() {
    let file = Path::new(CONFIG).join("config.yaml");
    configure("chanel: stable\n");
    update("r1").is(1, &["config.yaml", "unknown field `chanel`", "channel"]);
    nd(&["status"]).is(0, &["Problem", "chanel"]);
    configure("channel: stable\n");
    fs::set_permissions(&file, PermissionsExt::from_mode(0o666)).unwrap();
    update("r1").is(1, &["config.yaml", "root"]);
    fs::set_permissions(&file, PermissionsExt::from_mode(0o644)).unwrap();
    chown(CONFIG, Some(NOBODY), None).unwrap();
    update("r1").is(1, &[CONFIG, "root"]);
    chown(CONFIG, Some(0), None).unwrap();
    // A link to another place is fine if that is as safe.
    fs::copy(&file, home("elsewhere.yaml")).unwrap();
    fs::remove_file(&file).unwrap();
    symlink(home("elsewhere.yaml"), &file).unwrap();
    update("r1").is(0, &[]);
    fs::remove_file(&file).unwrap();
    let theirs = home("theirs");
    fs::create_dir_all(&theirs).unwrap();
    fs::write(theirs.join("config.yaml"), "channel: stable\n").unwrap();
    chown(&theirs, Some(NOBODY), None).unwrap();
    symlink(theirs.join("config.yaml"), &file).unwrap();
    update("r2").is(1, &["root"]);
    assert_eq!(active(), "v2.14.0");
}

fn two_commands_at_once() {
    update("r1").is(0, &[]);
    let store = Store::open(&Path::new(STATE).join("store"), "v2.14.0".parse().unwrap());
    let started = std::time::Instant::now();
    update("r2").is(6, &[]);
    assert!(started.elapsed().as_millis() >= 700);
    nd(&["status"]).is(0, &["v2.14.0"]);
    drop(store);

    // Whoever comes second waits, and then finds what the first one did.
    times(&[("lock", 10_000)]);
    let all: Vec<_> = (0..4)
        .map(|n| {
            let name = if n % 2 == 0 { "r2" } else { "r3" };
            std::thread::spawn(move || update(name))
        })
        .collect();
    let codes: Vec<_> = all.into_iter().map(|t| t.join().unwrap()).collect();
    for output in &codes {
        assert!([0, 3].contains(&output.code), "{}", output.text);
    }
    assert_eq!(active(), "v2.14.2");
    nd(&["verify"]).is(0, &[]);
}

fn active_tree() -> PathBuf {
    let current = Path::new(STATE).join("store/current");
    let link = fs::canonicalize(current).unwrap();
    assert!(link.join("name").exists(), "{link:?}");
    link
}

fn changed_files_are_found() {
    configure_nowhere();
    update("r1").is(0, &[]);
    nd(&["verify"]).is(0, &["All files of v2.14.0 are as they were installed"]);
    fs::write(active_tree().join("name"), "x").unwrap();
    nd(&["verify"]).is(
        1,
        &[
            "changed: name",
            "1 files of v2.14.0 were changed",
            "nd-manager repair",
        ],
    );
    nd(&["repair"]).is(
        1,
        &["v2.14.0 is active", "changed: name", "registry.invalid"],
    );
    nd(&["repair", "--from", &layout("r2")]).is(1, &["agent", "is missing"]);
    nd(&["repair", "--from", &layout("r1")]).is(0, &["files of v2.14.0 are back", "restart"]);
    nd(&["verify"]).is(0, &[]);
    // This one is the same in both releases.
    fs::write(active_tree().join("usr/lib/netdata/apps"), "x").unwrap();
    update("r2").is(0, &[]);
    nd(&["verify"]).is(0, &[]);
}

fn damage_is_repaired() {
    update("r1").is(0, &[]);
    update("r2").is(0, &[]);
    let state = Path::new(STATE);
    fs::write(state.join("changes.json"), "{").unwrap();
    update("r3").is(1, &["changes.json is damaged", "nd-manager repair"]);
    nd(&["status"]).is(0, &["Problem", "changes.json is damaged"]);
    nd(&["repair"]).is(
        0,
        &["Forgets which releases are held back", "v2.14.1 is active"],
    );
    update("r3").is(0, &[]);

    fs::write(state.join("store/state.json"), "{").unwrap();
    nd(&["rollback"]).is(1, &["nd-manager repair"]);
    nd(&["repair"]).is(0, &["v2.14.2 is active"]);
    nd(&["rollback", "v2.14.1"]).is(0, &[]);

    fs::remove_file(state.join("store/current")).unwrap();
    symlink("releases/nothing/tree", state.join("store/current")).unwrap();
    nd(&["status"]).is(0, &["Problem"]);
    update("r3").is(1, &["nd-manager repair"]);
    nd(&["repair"]).is(
        1,
        &[
            "nobody can tell",
            "v2.14.0, v2.14.1, v2.14.2",
            "rollback VERSION",
        ],
    );
    nd(&["rollback", "v2.14.1"]).is(0, &[]);
    assert_eq!(active(), "v2.14.1");
}

fn others_cannot_lead_root() {
    // The directories of the manager.
    fs::create_dir(RUN).unwrap();
    chown(RUN, Some(NOBODY), None).unwrap();
    update("r1").is(1, &[RUN, "root"]);
    fs::remove_dir(RUN).unwrap();
    fs::set_permissions(STATE, PermissionsExt::from_mode(0o775)).unwrap();
    update("r1").is(1, &[STATE, "let nobody else write"]);
    // Elsewhere on the way a sticky directory is fine, such as /tmp.
    for mode in [0o1775, 0o1777] {
        fs::set_permissions(STATE, PermissionsExt::from_mode(mode)).unwrap();
        update("r1").is(1, &[STATE, "can be changed by users other than root"]);
    }
    fs::set_permissions(STATE, PermissionsExt::from_mode(0o755)).unwrap();

    // A layout in the directory of a user, who changes it as they like.
    let theirs = home("their-layout");
    let copy = |from: &str| {
        let _ = fs::remove_dir_all(&theirs);
        let copied = Command::new("cp").arg("-r").arg(from).arg(&theirs).status();
        assert!(copied.unwrap().success());
        chown(&theirs, Some(NOBODY), None).unwrap();
    };
    let from = theirs.to_str().unwrap().to_owned();
    fs::write(home("secret"), "TOPSECRET").unwrap();
    fs::set_permissions(home("secret"), PermissionsExt::from_mode(0o600)).unwrap();
    for file in ["index.json", "oci-layout"] {
        copy(&layout("r1"));
        fs::remove_file(theirs.join(file)).unwrap();
        symlink(home("secret"), theirs.join(file)).unwrap();
        let output = nd(&["update", "--from", &from]);
        assert_eq!(output.code, 1, "{}", output.text);
        assert!(!output.text.contains("TOPSECRET"), "{}", output.text);

        fs::remove_file(theirs.join(file)).unwrap();
        let fifo = CString::new(theirs.join(file).to_str().unwrap()).unwrap();
        // SAFETY: the path is a valid string.
        assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o666) }, 0);
        // It would wait for ever, until the alarm of the test.
        nd(&["update", "--from", &from]).is(1, &[]);
    }
    // The signature decides, not the owner.
    copy(&layout("r1"));
    nd(&["update", "--from", &from]).is(0, &[]);

    // The Agent owns its run directory, and nothing there is followed.
    assert!(!Path::new(HOME).join("theirs/lock").exists());
    fs::remove_dir_all(theirs).unwrap();
}

fn free_bytes() -> u64 {
    use std::os::unix::ffi::OsStrExt;
    let state = std::ffi::CString::new(Path::new(STATE).as_os_str().as_bytes()).unwrap();
    // SAFETY: statvfs is plain data, valid for writing during the call.
    unsafe {
        let mut found: libc::statvfs = std::mem::zeroed();
        assert_eq!(libc::statvfs(state.as_ptr(), &mut found), 0);
        found.f_bavail as u64 * found.f_frsize as u64
    }
}

/// Leaves this many bytes free.
pub fn fill_disk_until(left: u64) {
    let fill = vec![1; (free_bytes() - left) as usize];
    fs::write(Path::new(STATE).join("fill"), fill).unwrap();
}

pub fn fill_disk() -> PathBuf {
    use std::io::{Seek, SeekFrom, Write};
    use std::os::fd::AsRawFd;
    let path = Path::new(STATE).join("fill");
    let mut file = fs::File::create(&path).unwrap();
    // On a slow system, what should meet the full disk is over before that many bytes are written. If this does not work,
    // they are.
    // SAFETY: fallocate() has no memory effects.
    unsafe { libc::fallocate(file.as_raw_fd(), 0, 0, free_bytes() as libc::off_t) };
    file.seek(SeekFrom::End(0)).unwrap();
    for size in [1 << 20, 4096, 1] {
        while file.write_all(&vec![1; size]).is_ok() {}
    }
    path
}

fn a_full_disk_changes_nothing() {
    update("r1").is(0, &[]);
    let fill = fill_disk();
    update("r2").is(1, &["Make room"]);
    // The archives are there, so only the records need space.
    nd(&["remove", "apps"]).is(1, &[]);
    assert_eq!(active(), "v2.14.0");
    nd(&["status"]).is(0, &[]);
    fs::remove_file(fill).unwrap();
    assert_eq!(
        names(&status()["components"]["installed"]),
        ["agent", "apps"]
    );
    update("r2").is(0, &[]);
    nd(&["verify"]).is(0, &[]);
}

/// In a container whose store cannot run programs.
fn special_noexec() {
    update("r1").is(1, &["noexec", STATE]);
    assert_eq!(active(), "");
}
