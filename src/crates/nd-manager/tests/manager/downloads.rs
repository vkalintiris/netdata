// SPDX-License-Identifier: GPL-3.0-or-later

//! Releases from registries: the commands, and the updates that the service starts.

use super::Test;
use super::commands::{fill_disk, fill_disk_until};
use super::crashes::{LOG, stride, traced};
use super::registry::{Fate, Registry, archives_of, configure_sources};
use super::releases::{BIG, layout};
use super::system::*;
use super::trace::KILLED;
use serde_json::{Value, json};
use std::ffi::CStr;
use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::process::ExitCode;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

pub const TESTS: &[Test] = &[
    ("releases_are_downloaded", releases_are_downloaded),
    ("old_versions_are_downloaded", old_versions_are_downloaded),
    ("components_are_downloaded", components_are_downloaded),
    ("changed_files_are_downloaded", changed_files_are_downloaded),
    ("rules_come_before_archives", rules_come_before_archives),
    ("bad_sources_are_left_out", bad_sources_are_left_out),
    ("downloads_are_resumed", downloads_are_resumed),
    ("archives_that_are_right_stay", archives_that_are_right_stay),
    (
        "old_archives_do_not_take_the_room",
        old_archives_do_not_take_the_room,
    ),
    (
        "a_damaged_layout_is_made_again",
        a_damaged_layout_is_made_again,
    ),
    ("a_disk_fills_up", a_disk_fills_up),
    ("the_downloader_has_its_user", the_downloader_has_its_user),
    (
        "nothing_of_a_downloader_stays",
        nothing_of_a_downloader_stays,
    ),
    ("downloads_of_two_commands", downloads_of_two_commands),
    ("withheld_updates_are_told", withheld_updates_are_told),
    ("files_of_the_configuration", files_of_the_configuration),
    ("a_first_release_is_awaited", a_first_release_is_awaited),
    (
        "the_service_ends_what_escaped",
        the_service_ends_what_escaped,
    ),
    ("commands_go_first", commands_go_first),
    ("the_service_updates", the_service_updates),
    ("what_needs_an_answer_waits", what_needs_an_answer_waits),
    ("an_update_replaces_the_agent", an_update_replaces_the_agent),
    (
        "a_release_that_failed_is_tried_again",
        a_release_that_failed_is_tried_again,
    ),
    (
        "an_administrator_leaves_a_release_during_an_update",
        an_administrator_leaves_a_release_during_an_update,
    ),
    (
        "components_that_failed_are_left_out",
        components_that_failed_are_left_out,
    ),
    ("restarts_do_not_hammer", restarts_do_not_hammer),
    ("updates_can_be_off", updates_can_be_off),
    ("windows_are_kept", windows_are_kept),
    ("the_clock_may_jump", the_clock_may_jump),
    ("a_trial_comes_before_updates", a_trial_comes_before_updates),
    ("a_stop_at_any_request", a_stop_at_any_request),
    ("a_stop_at_any_step", a_stop_at_any_step),
    (
        "an_update_from_a_registry_dies",
        an_update_from_a_registry_dies,
    ),
    ("the_service_dies_at_any_step", the_service_dies_at_any_step),
    (
        "an_update_ends_with_its_service",
        an_update_ends_with_its_service,
    ),
    ("the_downloader_dies", the_downloader_dies),
    ("special_namespaces", special_namespaces),
];

/// A downloader that was taken over: it leaves two processes behind, and one has nothing in common with it any more.
pub fn hostile() -> ExitCode {
    // SAFETY: this process has one thread, and its children only call plain functions.
    unsafe {
        if libc::fork() == 0 {
            libc::signal(libc::SIGTERM, libc::SIG_IGN);
            loop {
                libc::pause();
            }
        }
        let child = libc::fork();
        if child == 0 {
            if libc::fork() == 0 {
                libc::setsid();
                for fd in 0..10 {
                    libc::close(fd);
                }
                // Where that is allowed.
                libc::unshare(libc::CLONE_NEWUSER | libc::CLONE_NEWNS);
                loop {
                    libc::pause();
                }
            }
            libc::_exit(0);
        }
        libc::waitpid(child, std::ptr::null_mut(), 0);
    }
    nd_fetch::child::main()
}

fn blobs() -> Vec<String> {
    let dir = Path::new(STATE).join("downloads/blobs/sha256");
    let entries = fs::read_dir(dir).into_iter().flatten();
    entries
        .map(|e| format!("sha256:{}", e.unwrap().file_name().to_str().unwrap()))
        .collect()
}

fn record(name: &str) -> Value {
    let text = fs::read_to_string(Path::new(STATE).join(name)).unwrap_or("null".into());
    serde_json::from_str(&text).unwrap()
}

fn clean() {
    assert_eq!(blobs(), [""; 0]);
    assert_eq!(processes_of(FETCH), [0; 0]);
}

fn releases_are_downloaded() {
    let registry = Registry::with("r1");
    nd(&["check"]).is(
        0,
        &[
            "Components: agent, apps",
            "v2.14.0 is available: nd-manager update",
        ],
    );
    assert_eq!(status()["waits"]["reason"], "command");
    assert_eq!(active(), "");
    assert_eq!(registry.archives("r1").len(), 0);
    nd(&["update"]).is(
        0,
        &[
            "Downloading v2.14.0",
            "Installing v2.14.0",
            "v2.14.0 is active",
        ],
    );
    // Only the components that were chosen.
    assert_eq!(registry.archives("r1").len(), 2);
    clean();
    nd(&["update"]).is(0, &["already active"]);
    nd(&["check"]).is(0, &["v2.14.0 is active, and there is no newer release"]);
    assert_eq!(status()["waits"], Value::Null);
    registry.publish("stable", "r2");
    registry.log();
    nd(&["update"]).is(0, &["v2.14.1 is active"]);
    // The others are the same as before.
    assert_eq!(registry.archives("r2").len(), 1);
    nd(&["verify"]).is(0, &[]);
    let status = status();
    assert_eq!(status["newest"]["version"], "v2.14.1");
    assert_eq!(status["check"]["error"], Value::Null);
    nd(&["status"]).is(
        0,
        &[
            "Last look",
            " s ago\n",
            "Newest release    v2.14.1",
            "Updates           on",
        ],
    );
    nd_as(NOBODY, &["status"]).is(0, &["Newest release    v2.14.1"]);
    clean();

    // The channel is the tag.
    reset();
    registry.configure("channel: nightly");
    nd(&["update"]).is(1, &["no such release"]);
    registry.publish("nightly", "nightly");
    nd(&["update"]).is(0, &["v2.14.0-5-nightly is active"]);
}

fn old_versions_are_downloaded() {
    let registry = Registry::with("r2");
    registry.publish("v2.14.0", "r1");
    nd(&["update"]).is(0, &[]);
    registry.log();
    nd(&["rollback", "v2.14.0"]).is(0, &["Downloading v2.14.0", "v2.14.0 is active"]);
    assert_eq!(registry.archives("r1").len(), 1);
    clean();
    let held = nd(&["update"]).is(3, &["held back", "--accept-held"]);
    assert!(!held.text.contains("Downloading"));
    nd(&["update", "--accept-held"]).is(0, &[]);
    // Now it is in the store.
    registry.log();
    nd(&["rollback", "v2.14.0"]).is(0, &[]);
    assert_eq!(registry.log().len(), 0);
    nd(&["rollback", "v2.13.0"]).is(
        1,
        &["v2.13.0 is not on this system any more", "no such release"],
    );
    registry.publish("v2.13.0", "r2");
    nd(&["rollback", "v2.13.0"]).is(1, &["it has release v2.14.1 under the name of this one"]);
    registry.publish("v2.14.2", "r3");
    nd(&["rollback", "v2.14.2"]).is(3, &["that is an update"]);
    assert_eq!(registry.archives("r3").len(), 0);
    assert_eq!(active(), "v2.14.0");
}

fn components_are_downloaded() {
    let registry = Registry::with("r1");
    nd(&["update"]).is(0, &[]);
    registry.log();
    nd(&["add", "manual"]).is(0, &["Adds: manual", "Downloading"]);
    assert_eq!(registry.archives("r1").len(), 1);
    // What is here needs neither a source nor its user.
    drop(registry);
    users("");
    nd(&["remove", "manual"]).is(0, &["Goes away: manual"]);
    nd(&["add", "manual"]).is(0, &["Adds: manual"]);
    nd(&["add", "gpu"]).is(1, &["netdata-fetch"]);
}

fn changed_files_are_downloaded() {
    let registry = Registry::with("r1");
    nd(&["update"]).is(0, &[]);
    let _service = Service::with("v2.14.0");
    registry.log();
    nd(&["repair"]).is(0, &["All files of v2.14.0"]);
    let tree = fs::canonicalize(Path::new(STATE).join("store/current")).unwrap();
    fs::write(tree.join("behaviour"), "dies").unwrap();
    fs::remove_file(tree.join("usr/lib/netdata/apps")).unwrap();
    nd(&["repair"]).is(0, &["changed: behaviour", "files of v2.14.0 are back"]);
    // The archive of the lost file still has it.
    assert_eq!(registry.archives("r1").len(), 1);
    nd(&["verify"]).is(0, &[]);
    runs("v2.14.0");
    assert_eq!(count("start"), 1);
    clean();
}

/// Everything that can keep a release out is found out before the first archive.
fn rules_come_before_archives() {
    let registry = Registry::with("r1");
    registry.publish("stable", "major");
    update("r1").is(0, &[]);
    update("dies").is(0, &[]);
    nd(&["rollback"]).is(0, &[]);
    for (name, code, text, reason) in [
        ("major", 3, "--accept-major", "major"),
        ("dies", 3, "held back", "held"),
        ("strange", 3, "held back", "held"),
        ("later", 3, "needs version v2.14.3", "package"),
        ("elsewhere", 3, "held back", "held"),
        ("old", 1, "it may be an old copy", ""),
        ("nightly", 1, "another channel", ""),
        ("forged", 1, "sign", ""),
    ] {
        registry.publish("stable", name);
        nd(&["update"]).is(code, &[text]);
        assert_eq!(registry.archives(name).len(), 0, "{name}");
        let status = status();
        if reason.is_empty() {
            let error = status["check"]["error"].as_str().unwrap();
            assert!(error.contains(text), "{name}: {error}");
        } else {
            assert_eq!(status["waits"]["reason"], reason, "{name}");
            // The service sees no error in this.
            nd(&["update", "--unattended"]).is(0, &[text]);
            nd(&["check"]).is(0, &[text]);
        }
        clean();
    }
    for (name, text, reason) in [
        ("strange", "cannot use the policy", "package"),
        ("elsewhere", "stays on the version it has", "components"),
    ] {
        registry.publish("stable", name);
        nd(&["update", "--accept-held"]).is(3, &[text]);
        assert_eq!(status()["waits"]["reason"], reason);
        assert_eq!(registry.archives(name).len(), 0, "{name}");
    }
    assert_eq!(active(), "v2.14.0");

    registry.publish("stable", "bigger");
    let fill = fill_disk();
    nd(&["update"]).is(1, &["Make room"]);
    assert_eq!(registry.archives("bigger").len(), 0);
    fs::remove_file(&fill).unwrap();
    // Enough for the release and what has to stay free, but not for its archive too.
    let left = (64 << 20) + BIG as u64 * 3 / 2;
    fill_disk_until(left);
    registry.configure("components: [big]");
    nd(&["update"]).is(1, &["Make room"]);
    assert_eq!(registry.archives("bigger").len(), 0);
    registry.configure("");
    fs::remove_file(fill).unwrap();
    nd(&["update"]).is(0, &["v2.14.2 is active"]);
    // A newer package is not too old any more.
    registry.publish("stable", "later");
    nd(&["update"]).is(3, &[]);
    nd(&["status"]).is(0, &["Waiting", "package"]);
    fs::write(home("version"), "v2.14.3").unwrap();
    assert_eq!(status()["waits"], Value::Null);
    nd(&["update"]).is(0, &["v2.14.3 is active"]);
}

fn bad_sources_are_left_out() {
    let (one, two, three) = (
        Registry::with("forged"),
        Registry::with("old"),
        Registry::with("r2"),
    );
    update("r1").is(0, &[]);
    configure_sources(&[&one, &two, &three], "");
    nd(&["update"]).is(
        0,
        &[
            &one.repository(),
            &two.repository(),
            "it may be an old copy",
            "v2.14.1 is active",
        ],
    );
    assert_eq!(one.archives("forged").len() + two.archives("old").len(), 0);
    // The archives too come from wherever they are.
    let (one, two) = (Registry::with("r3"), Registry::with("r3"));
    configure_sources(&[&one, &two], "");
    let archives = archives_of("r3");
    one.judge(
        move |request| match archives.iter().any(|a| request.path.ends_with(a)) {
            true => Fate::Status(404),
            false => Fate::Answer,
        },
    );
    nd(&["update"]).is(0, &[&one.repository(), "v2.14.2 is active"]);
    assert_eq!(two.archives("r3").len(), 1);
}

fn downloads_are_resumed() {
    let registry = Registry::with("big");
    let archive = |name: &str| {
        let size = |digest: &String| {
            let hex = digest.strip_prefix("sha256:").unwrap();
            fs::metadata(format!("{}/blobs/sha256/{hex}", layout(name)))
                .unwrap()
                .len()
        };
        archives_of(name).into_iter().max_by_key(size).unwrap()
    };
    let cut = |name: &str| {
        let big = archive(name);
        registry.judge(move |request| match request.path.ends_with(&big) {
            true if request.from == 0 => Fate::Cut(BIG / 2),
            true => Fate::Status(404),
            false => Fate::Answer,
        });
    };
    cut("big");
    nd(&["update"]).is(1, &["no source could deliver"]);
    assert_eq!(status()["check"]["failures"], 1);
    let kept = Path::new(STATE)
        .join("downloads/blobs/sha256")
        .join(&archive("big")["sha256:".len()..]);
    assert_eq!(fs::metadata(&kept).unwrap().len(), BIG as u64 / 2);
    // A newer release needs other files, and those of the old one do not stay.
    registry.publish("stable", "bigger");
    cut("bigger");
    nd(&["update"]).is(1, &[]);
    assert!(!kept.exists());
    assert!(blobs().contains(&archive("bigger")));
    registry.log();
    registry.be_good();
    nd(&["update"]).is(0, &["v2.14.2 is active"]);
    let requests = registry.archives("bigger");
    assert!(
        requests
            .iter()
            .all(|r| !r.path.ends_with(&archive("bigger")) || r.from == BIG / 2),
        "{requests:?}"
    );
    clean();

    // A file that was changed meanwhile is downloaded again.
    reset();
    registry.configure("");
    cut("bigger");
    nd(&["update"]).is(1, &[]);
    assert!(!blobs().is_empty());
    // Nobody knows when this one can be installed, so nothing is kept for it.
    registry.publish("stable", "later");
    nd(&["update"]).is(3, &["needs version"]);
    clean();
    registry.publish("stable", "bigger");
    cut("bigger");
    nd(&["update"]).is(1, &[]);
    let path = Path::new(STATE)
        .join("downloads/blobs/sha256")
        .join(&archive("bigger")["sha256:".len()..]);
    fs::write(path, vec![7; BIG / 3]).unwrap();
    registry.be_good();
    nd(&["update"]).is(0, &["v2.14.2 is active"]);
    nd(&["verify"]).is(0, &[]);
}

fn archives_that_are_right_stay() {
    // Each attempt to install this one fails, but it is downloaded only once.
    let registry = Registry::with("unusable");
    for turn in 0..3 {
        nd(&["update"]).is(1, &["component apps: ", "more than the 1 entries"]);
        assert_eq!(blobs().len(), 3);
        let requests = registry.archives("unusable").len();
        assert_eq!(requests, if turn == 0 { 3 } else { 0 });
    }

    // Those that something damages after the downloader has checked them do not stay.
    let archives = archives_of("bigger");
    let big = &archives[archives.len() - 1];
    for removed in [false, true] {
        reset();
        registry.configure("");
        registry.publish("stable", "bigger");
        let last = big.clone();
        registry.judge(move |request| {
            if request.path.ends_with(&last) {
                for digest in blobs().iter().filter(|digest| **digest != last) {
                    let path = downloaded(digest);
                    match removed {
                        true => fs::remove_file(path).unwrap(),
                        false => {
                            let size = fs::metadata(&path).unwrap().len();
                            fs::write(path, vec![7; size as usize]).unwrap();
                        }
                    }
                }
            }
            Fate::Answer
        });
        let text = if removed { "agent" } else { "is damaged" };
        nd(&["update"]).is(1, &[text]);
        assert_eq!(blobs(), [big.as_str()], "{removed}");
        registry.be_good();
        registry.log();
        nd(&["update"]).is(0, &["v2.14.2 is active"]);
        let requests = registry.archives("bigger");
        assert_eq!(requests.len(), 2, "{requests:?}");
        assert!(requests.iter().all(|r| !r.path.ends_with(big)));
        clean();
    }
}

fn downloaded(digest: &str) -> std::path::PathBuf {
    let dir = Path::new(STATE).join("downloads/blobs/sha256");
    dir.join(&digest["sha256:".len()..])
}

/// Leaves so many bytes of an archive behind.
fn interrupt(registry: &Registry, archive: &str, size: usize) {
    let archive = archive.to_owned();
    registry.judge(move |request| match request.path.ends_with(&archive) {
        true if request.from == 0 => Fate::Cut(size),
        true => Fate::Status(404),
        false => Fate::Answer,
    });
    nd(&["update"]).is(1, &["no source could deliver"]);
    assert_ne!(blobs(), [""; 0]);
    registry.be_good();
}

fn old_archives_do_not_take_the_room() {
    let registry = Registry::with("bigger");
    // How much room the release needs without any.
    let step = BIG as u64 / 8;
    let enough = (0..).map(|n| (64 << 20) + n * step).find(|left| {
        reset();
        registry.configure("");
        // Something like the directories of an interrupted download is there in both cases.
        nd(&["check"]).is(0, &[]);
        fill_disk_until(*left);
        nd(&["update"]).code == 0
    });
    reset();
    registry.configure("");
    registry.publish("stable", "big");
    interrupt(&registry, archives_of("big").last().unwrap(), BIG / 2);
    registry.publish("stable", "bigger");
    fill_disk_until(enough.unwrap() - step * 2);
    nd(&["update"]).is(0, &["v2.14.2 is active"]);

    // If there is not enough room without them either, somebody else can use it.
    for command in [&["update"][..], &["add", "manual"]] {
        reset();
        registry.configure("");
        update("r1").is(0, &[]);
        registry.publish("stable", "r2");
        interrupt(&registry, &archives_of("r2")[0], 100);
        fill_disk();
        nd(command).is(1, &["Make room"]);
        assert_eq!(blobs(), [""; 0], "{command:?}");
    }
}

fn a_damaged_layout_is_made_again() {
    let registry = Registry::with("r1");
    nd(&["update"]).is(0, &[]);
    nd(&["remove", "apps"]).is(0, &[]);
    registry.publish("stable", "r2");
    let marker = |dir: &str| Path::new(STATE).join(dir).join("oci-layout");
    let content = fs::read(marker("downloads")).unwrap();
    let damage = || {
        for dir in ["downloads", "empty-layout"] {
            fs::write(marker(dir), vec![0; content.len()]).unwrap();
        }
    };
    damage();
    nd(&["repair"]).is(0, &["v2.14.0 is active"]);
    for dir in ["downloads", "empty-layout"] {
        assert_eq!(fs::read(marker(dir)).unwrap(), content, "{dir}");
    }
    // Nobody has to know that.
    damage();
    nd(&["update"]).is(0, &["v2.14.1 is active"]);
    nd(&["add", "apps"]).is(0, &[]);
}

/// Somebody else needs the room that was there.
fn a_disk_fills_up() {
    let registry = Registry::with("bigger");
    update("r1").is(0, &[]);
    let archives = archives_of("bigger");
    registry.judge(move |request| {
        if archives.iter().any(|a| request.path.ends_with(a)) {
            fill_disk();
        }
        Fate::Answer
    });
    nd(&["update"]).is(1, &["space"]);
    assert_eq!(active(), "v2.14.0");
    registry.be_good();

    // The service cannot write down that it tried, so it does not. An update itself could.
    fs::remove_file(Path::new(STATE).join("fill")).unwrap();
    let obstacle = Path::new(STATE).join("schedule.json.new");
    fs::create_dir(&obstacle).unwrap();
    times(&[("look", 100), ("trial", 100), ("period", 1)]);
    registry.log();
    let service = Service::with("v2.14.0");
    wait_for("an update that is due", || {
        service_log().contains("schedule.json")
    });
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(registry.log().len(), 0);
    fs::remove_dir(obstacle).unwrap();
    runs("v2.14.2");
    service.stop();
    clean();
}

fn the_downloader_has_its_user() {
    let registry = Registry::with("r1");
    for (entry, text) in [
        ("", "does not exist: install the 'netdata' package again"),
        ("netdata-fetch:x:0:7002::/:/bin/sh\n", "privileges of root"),
        ("netdata-fetch:x:7002:0::/:/bin/sh\n", "privileges of root"),
        (
            "netdata-fetch:x:7001:7002::/:/bin/sh\n",
            "'netdata-fetch' and 'netdata' have the same number",
        ),
    ] {
        users(entry);
        nd(&["update"]).is(1, &[text]);
        assert!(status()["check"]["error"].as_str().unwrap().contains(text));
    }
    assert_eq!(registry.log().len(), 0);
    // Nothing else needs it.
    update("r1").is(0, &[]);
}

fn nothing_of_a_downloader_stays() {
    let registry = Registry::with("r1");
    programs(
        &["/proc/self/exe", "nd-manager"],
        &["/proc/self/exe", "hostile"],
    );
    // The last request for an archive finds the processes that the one for the document left, or not.
    let (send, seen) = mpsc::channel();
    let archives = archives_of("r1");
    registry.judge(move |request| {
        if archives.iter().any(|a| request.path.ends_with(a)) {
            send.send(processes_of(FETCH).len()).unwrap();
        }
        Fate::Answer
    });
    nd(&["update"]).is(0, &["v2.14.0 is active"]);
    clean();
    // The downloader and its two.
    assert_eq!(seen.iter().next(), Some(3));

    // What it left is gone before anything is installed, and also if the command itself was killed.
    registry.publish("stable", "r2");
    registry.judge(|_| Fate::Stall(0));
    let mut command = part(&["nd-manager", "update"]);
    let mut child = command.stdout(std::process::Stdio::null()).spawn().unwrap();
    wait_for("the downloader", || processes_of(FETCH).len() == 3);
    child.kill().unwrap();
    child.wait().unwrap();
    wait_for("the end of the downloader", || {
        processes_of(FETCH).len() == 2
    });
    registry.be_good();
    nd(&["update"]).is(0, &["v2.14.1 is active"]);
    if !can_trace() {
        // Nobody knows whose they are. The files they may have are read as if they were hostile anyway.
        assert_eq!(processes_of(FETCH).len(), 2);
        end_downloaders();
        wait_for("their end", || processes_of(FETCH).is_empty());
    }
    clean();

    // While there are some, nothing is installed. This command has no right to kill them.
    registry.publish("stable", "r3");
    let mut command = part(&["nd-manager", "update"]);
    // SAFETY: prctl() may be called between fork and exec.
    unsafe {
        std::os::unix::process::CommandExt::pre_exec(&mut command, || {
            const CAP_KILL: libc::c_ulong = 5;
            match libc::prctl(libc::PR_CAPBSET_DROP, CAP_KILL, 0, 0, 0) {
                0 => Ok(()),
                _ => Err(std::io::Error::last_os_error()),
            }
        })
    };
    finish(command).is(1, &["do not end", "Nothing was installed"]);
    assert_eq!(active(), "v2.14.1");
    end_downloaders();
    wait_for("their end", || processes_of(FETCH).is_empty());
}

/// Without this capability nobody can tell to which container a process belongs.
fn can_trace() -> bool {
    let status = fs::read_to_string("/proc/self/status").unwrap();
    let set = status.lines().find_map(|l| l.strip_prefix("CapEff:\t"));
    u64::from_str_radix(set.unwrap(), 16).unwrap() & 1 << 19 != 0
}

/// With the capabilities to make namespaces and to look into them.
fn special_namespaces() {
    assert!(can_trace());
    // A process of the downloader's user that waits to be killed.
    let start = |namespaces, root: Option<&CStr>| {
        // SAFETY: this process has one thread, and the child only makes system calls.
        unsafe {
            let child = libc::fork();
            if child == 0 {
                let is_ready = libc::unshare(namespaces) == 0
                    && root.is_none_or(|root| libc::chroot(root.as_ptr()) == 0)
                    && libc::setresuid(FETCH, FETCH, FETCH) == 0;
                if is_ready {
                    loop {
                        libc::pause();
                    }
                }
                libc::_exit(1);
            }
            child
        }
    };
    let ended = |pid| {
        // SAFETY: there is nowhere to write to.
        unsafe { libc::waitpid(pid, std::ptr::null_mut(), libc::WNOHANG) == pid }
    };
    // In a container a user can have the same number.
    let other = start(libc::CLONE_NEWNS, Some(c"/opt/t"));
    // systemd gives the service a view of its own of the same files.
    let ours = [start(libc::CLONE_NEWNS, None), start(0, None)];
    wait_for("the processes", || processes_of(FETCH).len() == 3);
    let registry = Registry::with("r1");
    programs(
        &["/proc/self/exe", "nd-manager"],
        &["/proc/self/exe", "hostile"],
    );
    let (send, seen) = mpsc::channel();
    registry.judge(move |_| {
        send.send(processes_of(FETCH).len()).unwrap();
        Fate::Answer
    });
    nd(&["update"]).is(0, &["v2.14.0 is active"]);
    // Ours are gone before the first request. There are the downloader, its two, and the one of the container.
    assert_eq!(seen.try_iter().next(), Some(4));
    assert_eq!(processes_of(FETCH), [other]);
    assert!(ours.into_iter().all(ended));
    // SAFETY: it is a child that was not waited for.
    unsafe { libc::kill(other, libc::SIGKILL) };
    wait_for("its end", || ended(other));
}

fn downloads_of_two_commands() {
    let registry = Registry::with("r1");
    let (send, asked) = mpsc::channel();
    registry.judge(move |_| {
        send.send(()).unwrap();
        std::thread::sleep(Duration::from_millis(1500));
        Fate::Answer
    });
    let first = std::thread::spawn(|| nd(&["update"]));
    asked.recv().unwrap();
    registry.be_good();
    nd(&["update"]).is(6, &["downloads a release", "try again later"]);
    nd(&["check"]).is(6, &[]);
    // That one is not a check, and changes nothing about it.
    assert_eq!(status()["check"], Value::Null);
    // Nobody waits for the download of another who needs none.
    update("r1").is(0, &[]);
    registry.be_good();
    first.join().unwrap().is(0, &[]);

    // What another command changes during a download counts.
    assert_eq!(
        status()["components"]["installed"],
        json!(["agent", "apps"])
    );
    registry.publish("stable", "r2");
    let archive = archives_of("r2")[0].clone();
    registry.judge(move |request| {
        if request.path.ends_with(&archive) {
            nd(&["remove", "apps"]).is(0, &["Goes away: apps"]);
        }
        Fate::Answer
    });
    nd(&["update"]).is(0, &["v2.14.1 is active"]);
    assert_eq!(status()["components"]["installed"], json!(["agent"]));
}

fn withheld_updates_are_told() {
    let registry = Registry::with("ancient");
    nd(&["update"]).is(0, &[]);
    let told = nd(&["status"]).is(
        0,
        &[
            "Newest release    v2.14.0",
            "Problem",
            "knows no release after v2.14.0",
            "days old",
        ],
    );
    assert!(told.text.contains("nd-manager check"));
    registry.publish("stable", "r2");
    nd(&["check"]).is(0, &["v2.14.1 is available"]);
    assert_eq!(status()["problems"], json!([]));
}

fn files_of_the_configuration() {
    let registry = Registry::with("r1");
    let theirs = home("their-file");
    fs::write(&theirs, "{}").unwrap();
    std::os::unix::fs::chown(&theirs, Some(NOBODY), None).unwrap();
    for name in ["ca_file", "credentials_file"] {
        registry.configure("");
        let file = Path::new(CONFIG).join("config.yaml");
        let text = fs::read_to_string(&file).unwrap();
        fs::write(&file, format!("{text}  {name}: {}\n", theirs.display())).unwrap();
        nd(&["update"]).is(1, &["their-file can be changed by users other than root"]);
    }
    assert_eq!(registry.log().len(), 0);
    fs::remove_file(theirs).unwrap();
}

/// Often enough for a test. An Agent that is silent for a while on a busy host is none of its business.
fn eager() {
    times(&[
        ("answer", 3000),
        ("silence", 10_000),
        // The disk of a busy host can hold up the service itself for some seconds.
        ("loading", 20_000),
        ("look", 100),
        ("trial", 100),
        ("period", 400),
        ("retry", 100),
        ("first_retry", 100),
        ("longest_first_retry", 1000),
        ("spread", 200),
    ]);
}

fn a_first_release_is_awaited() {
    times(&[
        ("look", 100),
        ("trial", 100),
        ("first_retry", 200),
        ("longest_first_retry", 60_000),
    ]);
    let registry = Registry::with("r1");
    let count = Arc::new(AtomicUsize::new(0));
    let counter = count.clone();
    registry.judge(move |_| {
        counter.fetch_add(1, Ordering::SeqCst);
        Fate::Status(404)
    });
    let service = Service::start();
    wait_for("the service", || status()["service"].is_object());
    wait_for("four attempts", || {
        status()["check"]["failures"].as_u64() >= Some(4)
    });
    let failures = record("checks.json")["failures"].as_u64().unwrap();
    assert!(failures < 8, "{failures}");
    // Nothing is left of those that have ended.
    let zombies = || {
        let entries = fs::read_dir("/proc").unwrap().flatten();
        let stats = entries.filter_map(|e| fs::read_to_string(e.path().join("stat")).ok());
        let parent = format!(" Z {} ", service.0.id());
        stats.filter(|stat| stat.contains(&parent)).count()
    };
    wait_for("no dead children", || zombies() == 0);
    // Whatever the umask is. The group of the service is that of the Agent.
    for dir in ["downloads", "downloads/blobs", "downloads/blobs/sha256"] {
        let mode = fs::metadata(Path::new(STATE).join(dir)).unwrap().mode();
        assert_eq!(mode & 0o777, 0o700, "{dir}");
    }
    // Each pause is about twice as long as the last.
    let wait = record("schedule.json")["wait"].clone();
    let millis =
        wait["secs"].as_u64().unwrap() * 1000 + wait["nanos"].as_u64().unwrap() / 1_000_000;
    assert!((700..10_000).contains(&millis), "{millis}");
    nd(&["status"]).is(
        0,
        &[
            "the service downloads one",
            "failed",
            "no such release",
            "nothing is installed",
        ],
    );
    registry.be_good();
    runs("v2.14.0");
    assert!(service_log().contains("Installing v2.14.0"));
    wait_for("the end of the update", || {
        status()["updates"]["running"] == false
    });
    assert_eq!(status()["check"]["failures"], 0);
    service.stop();
    clean();
}

/// An update that is stopped cannot end what its downloader left, and the next one would not find it.
fn the_service_ends_what_escaped() {
    use std::os::unix::process::CommandExt;
    // A process of the downloader's user, as a child of this process or of the one that comes from the command.
    let wait = || {
        // SAFETY: this runs between fork and exec or in a process with one thread, and only makes system calls.
        unsafe {
            let child = libc::fork();
            if child == 0 {
                // One tells whoever waits for the exec that it has happened.
                for fd in 3..100 {
                    libc::close(fd);
                }
                libc::setresuid(FETCH, FETCH, FETCH);
                loop {
                    libc::pause();
                }
            }
            child
        }
    };
    if can_trace() {
        // Then every update finds all of them.
        return;
    }
    let registry = Registry::with("r1");
    let (send, asked) = mpsc::channel();
    registry.judge(move |_| {
        let _ = send.send(processes_of(FETCH).len());
        Fate::Stall(0)
    });
    programs(
        &["/proc/self/exe", "nd-manager"],
        &["/proc/self/exe", "hostile"],
    );
    let mut command = part(&["nd-manager", "run", "-D"]);
    // SAFETY: as above.
    unsafe {
        command.pre_exec(move || {
            wait();
            Ok(())
        })
    };
    // This one belongs to somebody else, as far as the service can tell.
    let other = wait();
    let service = Service::of(command);
    // Its own was gone before: there are the downloader, its two, and the other one.
    let found = asked.recv_timeout(Duration::from_secs(20)).unwrap();
    assert_eq!(found, 4);
    wait_for("the update", || status()["updates"]["running"] == true);
    update("r2").is(0, &["Stopping", "v2.14.1 runs"]);
    wait_for("the end of what escaped", || processes_of(FETCH) == [other]);
    service.stop();

    // Nor does the end of the service leave any.
    reset();
    registry.configure("");
    programs(
        &["/proc/self/exe", "nd-manager"],
        &["/proc/self/exe", "hostile"],
    );
    let service = Service::start();
    wait_for("the downloader", || processes_of(FETCH).len() == 4);
    service.stop();
    assert_eq!(processes_of(FETCH), [other]);
    // SAFETY: it is a child that was not waited for.
    unsafe {
        libc::kill(other, libc::SIGKILL);
        libc::waitpid(other, std::ptr::null_mut(), 0);
    }
}

fn commands_go_first() {
    let registry = Registry::with("r1");
    let (send, asked) = mpsc::channel();
    registry.judge(move |_| {
        let _ = send.send(());
        Fate::Stall(0)
    });
    let service = Service::start();
    asked.recv_timeout(Duration::from_secs(20)).unwrap();
    wait_for("the update", || status()["updates"]["running"] == true);
    nd(&["status"]).is(0, &["one is running now"]);
    let start = Instant::now();
    update("r2").is(
        0,
        &["Stopping the update that the service runs", "v2.14.1 runs"],
    );
    assert!(start.elapsed() < Duration::from_secs(2));
    registry.be_good();
    service.stop();

    // Also one that downloads itself.
    reset();
    let registry = Registry::with("r1");
    let mut first = true;
    let (send, asked) = mpsc::channel();
    registry.judge(move |_| {
        let _ = send.send(());
        if std::mem::replace(&mut first, false) {
            Fate::Stall(0)
        } else {
            Fate::Answer
        }
    });
    let service = Service::start();
    asked.recv_timeout(Duration::from_secs(20)).unwrap();
    wait_for("the update", || status()["updates"]["running"] == true);
    nd(&["update"]).is(0, &["Stopping", "v2.14.0 runs"]);
    service.stop();
    clean();
}

fn the_service_updates() {
    let registry = Registry::with("r1");
    nd(&["update"]).is(0, &[]);
    eager();
    let service = Service::with("v2.14.0");
    let pid = status()["service"]["pid"].clone();
    registry.publish("stable", "r2");
    runs("v2.14.1");
    settled();
    registry.publish("stable", "bad");
    wait_for("the return", || status()["held"]["version"] == "v2.14.3");
    runs("v2.14.1");
    // And it does not come again.
    let starts = count("start bad");
    wait_for("the hold", || status()["waits"]["reason"] == "held");
    let checks = record("checks.json")["number"].as_u64().unwrap();
    wait_for("more looks", || {
        record("checks.json")["number"].as_u64().unwrap() > checks + 2
    });
    assert_eq!(count("start bad"), starts);
    assert_eq!(status()["service"]["pid"], pid);
    assert_eq!(count("overlap"), 0);
    service.stop();
    clean();
}

fn what_needs_an_answer_waits() {
    let registry = Registry::with("r1");
    nd(&["update"]).is(0, &[]);
    eager();
    let service = Service::with("v2.14.0");
    for (name, reason, text) in [
        (
            "major",
            "major",
            "v3.0.0: release v3.0.0 is a new major version",
        ),
        (
            "later",
            "package",
            "a new release: this release needs version v2.14.3",
        ),
        (
            "strange",
            "package",
            "v2.14.1: this nd-manager cannot use the policy",
        ),
        (
            "elsewhere",
            "components",
            "v2.14.1: this release is not built for",
        ),
    ] {
        registry.log();
        registry.publish("stable", name);
        wait_for(name, || {
            status()["waits"]["reason"] == reason && nd(&["status"]).text.contains(text)
        });
        nd(&["status"]).is(0, &["Waiting", text]);
        assert_eq!(status()["check"]["error"], Value::Null);
        assert_eq!(registry.archives(name).len(), 0);
    }
    // One that loses a component does not wait.
    registry.publish("stable", "others");
    runs("v2.14.1");
    assert!(service_log().contains("Goes away: "));
    assert_eq!(count("start"), 2);
    service.stop();
}

/// Whenever a child ends, the launcher kills what kept its privileges. With no_new_privs, an update looks like that.
fn an_update_replaces_the_agent() {
    use std::os::unix::process::CommandExt;
    let registry = Registry::with("r1");
    nd(&["update"]).is(0, &[]);
    eager();
    let mut command = part(&["nd-manager", "run", "-D"]);
    // SAFETY: prctl() may be called between fork and exec.
    unsafe {
        command.pre_exec(
            || match libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) {
                0 => Ok(()),
                _ => Err(std::io::Error::last_os_error()),
            },
        )
    };
    // Its processes end all the time.
    behave(Some("orphans"));
    let service = Service::of(command);
    runs("v2.14.0");
    behave(None);
    registry.publish("stable", "r2");
    runs("v2.14.1");
    settled();
    let checks = record("checks.json")["number"].as_u64().unwrap();
    wait_for("another look", || {
        record("checks.json")["number"].as_u64().unwrap() > checks + 1
    });
    let log = service_log();
    assert!(!log.contains("the update failed"), "{log}");
    service.stop();
    clean();
}

fn a_release_that_failed_is_tried_again() {
    let registry = Registry::with("r1");
    nd(&["update"]).is(0, &[]);
    eager();
    change_times(&[("held", 2000)]);
    let service = Service::with("v2.14.0");
    settled();
    registry.publish("stable", "bad");
    let fails = |times: u64| {
        wait_for("the failure", || status()["held"]["failures"] == times);
        assert_eq!(count("start bad"), times as usize * 2);
        runs("v2.14.0");
    };
    fails(1);
    let start = Instant::now();
    nd(&["update"]).is(3, &["held back"]);
    nd(&["status"]).is(0, &["Held back", "It is tried again in "]);
    fails(2);
    assert!(start.elapsed() > Duration::from_millis(1500));
    // Now it takes 7 times as long, also for a service that starts again.
    service.stop();
    let service = Service::with("v2.14.0");
    std::thread::sleep(Duration::from_secs(5));
    assert_eq!(count("start bad"), 4);
    // It was the fault of something else.
    behave(Some("good"));
    runs("v2.14.3");
    settled();
    assert_eq!(status()["held"], Value::Null);
    behave(None);

    // Nobody but the administrator knows why they left it.
    nd(&["rollback"]).is(0, &[]);
    nd(&["status"]).is(
        0,
        &["an administrator returned from it. It waits for a newer one"],
    );
    let starts = count("start bad");
    std::thread::sleep(Duration::from_secs(4));
    assert_eq!(count("start bad"), starts);
    assert_eq!(status()["held"]["next"], Value::Null);
    service.stop();
}

/// An update that began before an administrator returned from a release must not bring that back.
fn an_administrator_leaves_a_release_during_an_update() {
    let registry = Registry::with("r1");
    update("r1").is(0, &[]);
    eager();
    change_times(&[("held", 1)]);
    let service = Service::with("v2.14.0");
    settled();
    update("dies").is(4, &[]);
    std::thread::sleep(Duration::from_millis(500));
    service.stop();
    // From now on, an update would try it again.
    let schedule = fs::read_to_string(format!("{STATE}/schedule.json")).unwrap();
    let schedule: Value = serde_json::from_str(&schedule).unwrap();
    let waited: Duration = serde_json::from_value(schedule["held"]["waited"].clone()).unwrap();
    assert!(waited > Duration::from_millis(1), "{schedule}");
    registry.publish("stable", "dies");
    registry.log();
    let (asked, waits) = mpsc::channel();
    let (go_on, answer) = mpsc::channel::<()>();
    registry.judge(move |_| {
        if asked.send(()).is_ok() {
            let _ = answer.recv();
        }
        Fate::Answer
    });
    let unattended = std::thread::spawn(|| nd(&["update", "--unattended"]));
    waits.recv().unwrap();
    // Nobody but the administrator knows why.
    nd(&["update", "--accept-held", "--from", &layout("dies")]).is(0, &[]);
    nd(&["rollback"]).is(0, &["v2.14.0 is active"]);
    drop((go_on, waits));
    unattended.join().unwrap().is(0, &["held back"]);
    assert_eq!(active(), "v2.14.0");
    assert_eq!(status()["held"]["failures"], 0);
}

fn components_that_failed_are_left_out() {
    let registry = Registry::with("breaking");
    nd(&["update"]).is(0, &[]);
    let service = Service::with("v2.14.1");
    settled();
    registry.configure("components: [breaks]");
    let text = "with the components of the configuration, v2.14.1 failed: the Agent ended";
    for tries in 1..3 {
        // By hand it is tried each time.
        nd(&["update"]).is(4, &["exit code 3"]);
        runs("v2.14.1");
        assert_eq!(count("start"), 1 + tries * 3);
        settled();
        for command in [&["update", "--unattended"][..], &["check"]] {
            nd(command).is(0, &[text, "Change the list"]);
        }
        assert_eq!(count("start"), 1 + tries * 3);
        assert_eq!(status()["waits"]["reason"], "components");
    }
    registry.configure("components: [manual]");
    nd(&["update", "--unattended"]).is(0, &[]);
    wait_for("the other choice", || count("start") == 8);
    settled();
    service.stop();
}

fn restarts_do_not_hammer() {
    let registry = Registry::with("r1");
    registry.judge(|_| Fate::Status(404));
    let stop = |service: Service, kill: bool| match kill {
        true => drop(service),
        false => service.stop(),
    };
    for turn in 0..8 {
        let service = Service::start();
        wait_for("the service", || status()["service"].is_object());
        if turn == 0 {
            wait_for("the look", || status()["check"]["failures"] == 1);
        }
        std::thread::sleep(Duration::from_millis(100));
        stop(service, turn % 2 == 0);
    }
    assert_eq!(registry.log().len(), 1);

    // Also with a release, and a service that never lives until the answer.
    reset();
    update("r1").is(0, &[]);
    registry.configure("");
    times(&[("look", 100)]);
    let service = Service::with("v2.14.0");
    settled();
    service.stop();
    let mut schedule = record("schedule.json");
    schedule["wait"] = json!({"secs": 0, "nanos": 0});
    fs::write(Path::new(STATE).join("schedule.json"), schedule.to_string()).unwrap();
    let (send, asked) = mpsc::channel();
    registry.judge(move |_| {
        let _ = send.send(());
        Fate::Stall(0)
    });
    let service = Service::start();
    asked.recv_timeout(Duration::from_secs(20)).unwrap();
    drop(service);
    for turn in 0..6 {
        let service = Service::with("v2.14.0");
        std::thread::sleep(Duration::from_millis(100));
        stop(service, turn % 2 == 0);
    }
    assert_eq!(registry.log().len(), 1);

    // A system that loses power each day gets its updates too.
    times(&[("look", 100), ("save", 200)]);
    let mut schedule = record("schedule.json");
    schedule["wait"] = json!({"secs": 3, "nanos": 0});
    schedule["waited"] = json!({"secs": 0, "nanos": 0});
    // The time without a system does not count here.
    let restart = |mut schedule: Value| {
        schedule["counted"] = Value::Null;
        fs::write(Path::new(STATE).join("schedule.json"), schedule.to_string()).unwrap();
    };
    restart(schedule);
    registry.be_good();
    // None of them lives long enough alone. On a busy system, much of a second is gone before the time counts.
    let looked = (0..15).any(|_| {
        let service = Service::with("v2.14.0");
        std::thread::sleep(Duration::from_millis(1000));
        drop(service);
        restart(record("schedule.json"));
        !registry.log().is_empty()
    });
    assert!(looked);
    // After a look without an error, the next one is about a day later.
    let mut schedule = record("schedule.json");
    schedule["wait"] = json!({"secs": 0, "nanos": 0});
    restart(schedule);
    let service = Service::with("v2.14.0");
    wait_for("the success", || record("schedule.json")["failures"] == 0);
    let wait = record("schedule.json")["wait"]["secs"].as_u64().unwrap();
    assert!((43_200..=129_600).contains(&wait), "{wait}");
    service.stop();
}

fn updates_can_be_off() {
    let registry = Registry::with("r1");
    registry.configure("updates: false");
    eager();
    let service = Service::start();
    wait_for("the service", || status()["service"].is_object());
    std::thread::sleep(Duration::from_millis(500));
    nd(&["status"]).is(
        0,
        &[
            "off: run 'nd-manager update'",
            "no release is installed: run 'nd-manager update'",
        ],
    );
    assert_eq!(registry.log().len(), 0);
    nd(&["update"]).is(0, &["v2.14.0 runs"]);
    registry.publish("stable", "r2");
    registry.log();
    std::thread::sleep(Duration::from_millis(1000));
    assert_eq!(registry.log().len(), 0);
    // The service does not have to start again for this.
    registry.configure("updates: sometimes");
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(registry.log().len(), 0);
    assert!(service_log().contains("no updates until this is corrected"));
    registry.configure("");
    runs("v2.14.1");
    service.stop();
}

/// Days that are not today, nor yesterday or tomorrow.
pub fn closed() -> String {
    // SAFETY: tm is plain data the call fills in.
    let today = unsafe {
        let mut now: libc::tm = std::mem::zeroed();
        libc::localtime_r(&libc::time(std::ptr::null_mut()), &mut now);
        now.tm_wday as usize
    };
    let days = ["sun", "mon", "tue", "wed", "thu", "fri", "sat"];
    format!(
        "window: {{days: [{}, {}]}}",
        days[(today + 3) % 7],
        days[(today + 4) % 7]
    )
}

fn windows_are_kept() {
    let registry = Registry::with("r1");
    registry.configure(&closed());
    eager();
    // Nobody waits for days for a first release.
    let service = Service::start();
    runs("v2.14.0");
    settled();
    registry.publish("stable", "r2");
    registry.log();
    std::thread::sleep(Duration::from_millis(1000));
    assert_eq!(registry.log().len(), 0);
    nd(&["status"]).is(0, &["Updates           on, the next one is due. Only "]);
    // It opened, and closed before the download was finished.
    nd(&["update", "--unattended"]).is(0, &["v2.14.1 was downloaded", "opens again"]);
    assert_eq!(registry.archives("r2").len(), 1);
    let kept = blobs();
    assert_ne!(kept, [""; 0]);
    // A mere look does not know about the window.
    nd(&["check"]).is(0, &["v2.14.1 is available"]);
    assert_eq!(status()["waits"]["reason"], "window");
    assert_eq!(blobs(), kept);
    assert_eq!(active(), "v2.14.0");
    // Others have the same window, so an update does not start at once.
    change_times(&[("spread", 3_600_000)]);
    service.stop();
    registry.log();
    registry.configure("window: {days: [sun, mon, tue, wed, thu, fri, sat]}");
    let service = Service::with("v2.14.0");
    std::thread::sleep(Duration::from_millis(1500));
    assert_eq!(registry.log().len(), 0);
    nd(&["status"]).is(0, &["the next one is due"]);
    service.stop();
    change_times(&[("spread", 200)]);
    let service = Service::with("v2.14.0");
    runs("v2.14.1");
    // All of it was here, and is only checked.
    let size = |r: &super::registry::Request| r.from;
    assert!(registry.archives("r2").iter().all(|r| size(r) > 0));
    service.stop();
    clean();
}

/// As the service finds the record after its system started again with another time.
fn the_clock_may_jump() {
    let registry = Registry::with("r1");
    nd(&["update"]).is(0, &[]);
    times(&[("look", 100)]);
    let service = Service::with("v2.14.0");
    settled();
    service.stop();
    registry.log();
    let mut schedule = record("schedule.json");
    let file = Path::new(STATE).join("schedule.json");
    schedule["wait"] = json!({"secs": 43_200, "nanos": 0});
    schedule["waited"] = json!({"secs": 0, "nanos": 0});
    let now = schedule["counted"]["wall"]["secs"].as_u64().unwrap();
    let mut asked = Vec::new();
    // The same start of the system, one an hour ago, and one with a clock that was a year late or early.
    for (boot, wall) in [
        ("", now - 31_536_000),
        ("other", now - 3600),
        ("other", now + 31_536_000),
        ("other", now - 31_536_000),
    ] {
        let mut schedule = schedule.clone();
        schedule["counted"]["wall"]["secs"] = json!(wall);
        if !boot.is_empty() {
            schedule["counted"]["boot"] = json!(boot);
        }
        // Whatever the uptime of this host is, it does not count here.
        schedule["wait"]["secs"] = json!(43_200 + uptime());
        fs::write(&file, schedule.to_string()).unwrap();
        for _ in 0..3 {
            let service = Service::with("v2.14.0");
            std::thread::sleep(Duration::from_millis(300));
            service.stop();
        }
        asked.push(registry.log().len());
    }
    // One look too many, and only one.
    assert!(asked[3] > 0 && asked[3] <= 5, "{asked:?}");
    assert_eq!(asked[..3], [0, 0, 0]);
}

fn uptime() -> u64 {
    let text = fs::read_to_string("/proc/uptime").unwrap();
    text.split('.').next().unwrap().parse().unwrap()
}

fn a_trial_comes_before_updates() {
    let registry = Registry::with("r2");
    update("r1").is(0, &[]);
    eager();
    times(&[
        ("look", 100),
        ("trial", 1500),
        ("period", 100),
        ("retry", 100),
    ]);
    let service = Service::with("v2.14.0");
    std::thread::sleep(Duration::from_millis(800));
    assert_eq!(registry.log().len(), 0);
    assert_eq!(status()["updates"]["running"], false);
    runs("v2.14.1");
    service.stop();
}

/// One that is due at once, with a release that needs archives.
fn due(registry: &Registry) {
    reset();
    update("r1").is(0, &[]);
    registry.configure("");
    times(&[("look", 100), ("trial", 100), ("period", 1), ("retry", 100)]);
}

fn finishes(registry: &Registry) {
    registry.be_good();
    eager();
    let service = Service::start();
    runs("v2.14.1");
    settled();
    wait_for("the end of the update", || {
        status()["updates"]["running"] == false
    });
    nd(&["verify"]).is(0, &[]);
    assert_eq!(status()["problems"], json!([]));
    assert_eq!(status()["held"], Value::Null);
    service.stop();
}

/// The downloader is before each of its requests, or in the middle of the answer.
fn a_stop_at_any_request() {
    let registry = Registry::with("big");
    for number in 0.. {
        due(&registry);
        let (send, reached) = mpsc::channel();
        let mut count = 0;
        registry.judge(move |_| {
            count += 1;
            if count != number / 2 + 1 {
                return Fate::Answer;
            }
            let _ = send.send(());
            Fate::Stall(if number % 2 == 0 { 0 } else { 100 })
        });
        let mut service = Service::start();
        let is_reached = loop {
            match reached.recv_timeout(Duration::from_millis(50)) {
                Ok(()) => break true,
                Err(_) if active() == "v2.14.1" => break false,
                Err(_) => {}
            }
        };
        let start = Instant::now();
        service.signal(libc::SIGTERM);
        // The Agent may have just started, and not catch the signal yet. For the unit that is a success too.
        let code = service.end().code();
        assert!(matches!(code, Some(0 | 143)), "{number}: {code:?}");
        assert!(start.elapsed() < Duration::from_secs(2), "{number}");
        wait_for("the end of the downloader", || {
            processes_of(FETCH).is_empty()
        });
        if !is_reached {
            assert!(number > 8, "{number}");
            println!("  {number} moments");
            return;
        }
        assert_eq!(active(), "v2.14.0");
        finishes(&registry);
    }
}

/// Traces the update that the service starts. `what` says what happens at the step.
fn at_any_step(what: &str, mut check: impl FnMut(Service, usize)) {
    let registry = Registry::with("r2");
    for number in (1..).step_by(stride()) {
        due(&registry);
        let at = format!("{what}{number}");
        programs(
            &[
                "/proc/self/exe",
                "trace",
                &at,
                LOG,
                "/proc/self/exe",
                "nd-manager",
            ],
            &["/proc/self/exe", "downloader"],
        );
        let _ = fs::remove_file(LOG);
        let service = Service::start();
        let steps = || fs::read_to_string(LOG).unwrap_or_default().lines().count();
        wait_for("the step", || {
            steps() >= number
                || status()["check"].is_object() && status()["updates"]["running"] == false
        });
        let is_over = steps() < number;
        check(service, number);
        programs(
            &["/proc/self/exe", "nd-manager"],
            &["/proc/self/exe", "downloader"],
        );
        finishes(&registry);
        if is_over {
            assert!(number > 40, "{number}");
            println!("  {number} steps");
            return;
        }
    }
}

fn a_stop_at_any_step() {
    // The step itself sends the signal to the service, and the update goes on.
    at_any_step("stop:", |mut service, number| {
        if fs::read_to_string(LOG).unwrap().lines().count() < number {
            service.signal(libc::SIGTERM);
        }
        // 143 if the Agent did not know the signal yet: the unit allows it.
        assert!(
            [0, 143].contains(&service.end().code().unwrap()),
            "{number}"
        );
        assert_eq!(processes_of(FETCH), [0; 0]);
    });
}

/// It could install something that nobody tries.
fn an_update_ends_with_its_service() {
    for signal in [libc::SIGKILL, libc::SIGTERM] {
        reset();
        ends_with_its_service(signal);
    }
}

fn ends_with_its_service(signal: libc::c_int) {
    let registry = Registry::with("r1");
    let (send, asked) = mpsc::channel();
    // It goes on by itself only after 5 seconds.
    registry.judge(move |_| {
        let _ = send.send(());
        Fate::Stall(0)
    });
    let mut service = Service::start();
    asked.recv_timeout(Duration::from_secs(20)).unwrap();
    wait_for("the update", || status()["updates"]["running"] == true);
    let text = fs::read_to_string(Path::new(RUN).join("status.json")).unwrap();
    let text: Value = serde_json::from_str(&text).unwrap();
    let updater = text["updater"]["pid"].as_i64().unwrap() as i32;
    // SAFETY: signal 0 only asks.
    let has_ended = || unsafe { libc::kill(updater, 0) != 0 };
    if signal == libc::SIGTERM {
        // Even one that does not react is gone before the service is.
        // SAFETY: kill() has no memory effects.
        assert_eq!(unsafe { libc::kill(updater, libc::SIGSTOP) }, 0);
    }
    let start = Instant::now();
    service.signal(signal);
    service.end();
    if signal == libc::SIGTERM {
        assert!(has_ended());
    } else {
        wait_for("the end of the update", has_ended);
        assert!(start.elapsed() < Duration::from_secs(3));
    }
    wait_for("the end of the downloader", || {
        processes_of(FETCH).is_empty()
    });
}

fn the_service_dies_at_any_step() {
    at_any_step("parent:", |mut service, number| {
        if fs::read_to_string(LOG).unwrap().lines().count() < number {
            service.signal(libc::SIGKILL);
        }
        service.end();
        // Nobody stops the Agent here, as a service manager would.
        for pid in processes_of(7001) {
            // SAFETY: kill() has no memory effects.
            unsafe { libc::kill(pid, libc::SIGKILL) };
        }
        wait_for("the end of the update", || processes_of(FETCH).is_empty());
    });
}

fn an_update_from_a_registry_dies() {
    let registry = Registry::with("r2");
    for number in (1..).step_by(stride()) {
        reset();
        update("r1").is(0, &[]);
        registry.configure("");
        let output = finish(traced(number, &["update"]));
        if output.code != KILLED {
            output.is(0, &[]);
            assert!(number > 40, "{number}");
            println!("  {number} steps");
            return;
        }
        let now = active();
        assert!(["v2.14.0", "v2.14.1"].contains(&now.as_str()), "{now}");
        nd(&["verify"]).is(0, &[]);
        nd(&["update"]).is(0, &[]);
        assert_eq!(active(), "v2.14.1", "step {number}");
        assert_eq!(status()["problems"], json!([]));
        clean();
    }
}

fn the_downloader_dies() {
    let registry = Registry::with("big");
    for number in 0.. {
        reset();
        registry.configure("");
        let mut count = 0;
        let (send, reached) = mpsc::channel();
        registry.judge(move |_| {
            count += 1;
            if count != number / 2 + 1 {
                return Fate::Answer;
            }
            send.send(()).unwrap();
            Fate::Kill(if number % 2 == 0 { 0 } else { 100_000 })
        });
        let output = nd(&["update"]);
        if reached.try_recv().is_err() {
            output.is(0, &[]);
            assert!(number > 8, "{number}");
            println!("  {number} moments");
            return;
        }
        output.is(1, &["the downloader failed unexpectedly"]);
        assert_eq!(active(), "");
        nd(&["update"]).is(0, &["v2.14.1 is active"]);
        nd(&["verify"]).is(0, &[]);
        clean();
    }
}
