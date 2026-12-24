// SPDX-License-Identifier: GPL-3.0-or-later

//! `nd-manager migrate`: what goes wrong between the earlier Agent and the new one. An Agent has to go on.

use super::Test;
use super::crashes::{LOG, stride, traced};
use super::migrate::*;
use super::registry::{Fate, Registry};
use super::system::*;
use super::trace::KILLED;
use std::fs::{self, File, Permissions};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{FileExt, MetadataExt, PermissionsExt, chown, symlink};
use std::os::unix::process::CommandExt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

pub const TESTS: &[Test] = &[
    ("special_noexec_migrate", special_noexec_migrate),
    (
        "static_changes_during_the_copy",
        static_changes_during_the_copy,
    ),
    (
        "static_returns_after_a_failure",
        static_returns_after_a_failure,
    ),
    (
        "static_returns_if_the_new_does_not_start",
        static_returns_if_the_new_does_not_start,
    ),
    ("static_returns_dies_anywhere", static_returns_dies_anywhere),
    (
        "static_started_again_after_the_copy",
        static_started_again_after_the_copy,
    ),
    ("static_is_not_stopped_often", static_is_not_stopped_often),
    (
        "static_that_is_off_meanwhile_stays_off",
        static_that_is_off_meanwhile_stays_off,
    ),
    (
        "static_with_a_directory_in_use",
        static_with_a_directory_in_use,
    ),
    ("files_of_setuid_plugins", files_of_setuid_plugins),
    ("static_without_systemd", static_without_systemd),
    (
        "static_that_root_may_not_look_at",
        static_that_root_may_not_look_at,
    ),
    ("static_in_the_same_directory", static_in_the_same_directory),
    ("static_needs_room_once", static_needs_room_once),
    (
        "static_grows_during_the_download",
        static_grows_during_the_download,
    ),
    ("static_beside_packages", static_beside_packages),
    ("static_leaves_no_privileges", static_leaves_no_privileges),
    ("service_that_does_not_stop", service_that_does_not_stop),
    ("service_that_does_not_start", service_that_does_not_start),
    ("service_off_after_a_crash", service_off_after_a_crash),
    ("migrate_unattended", migrate_unattended),
    (
        "migrate_names_plugins_of_users",
        migrate_names_plugins_of_users,
    ),
    ("way_back_has_one_version", way_back_has_one_version),
    ("user_of_a_directory_service", user_of_a_directory_service),
    ("directories_of_another_user", directories_of_another_user),
    (
        "static_state_behind_a_link_of_others",
        static_state_behind_a_link_of_others,
    ),
];

const PROGRESS: &str = "/run/netdata-manager/migration.json";

fn there(path: &str) -> String {
    format!("{STATIC}/{path}")
}

/// The Agent of the static installation goes on, with a unit that a restart of the system starts.
#[track_caller]
fn static_goes_on() {
    assert_eq!((static_agents().len(), services().len()), (1, 0));
    assert_eq!(text(KEPT), KEPT_UNIT);
    assert_eq!(count("start"), 0);
    assert!(!exists(there(".moved-to-nd-manager")));
    let list = text(format!("{STATE}/before"));
    assert!(
        list.contains("static /") || list.contains("copying /"),
        "{list}"
    );
}

/// Files that change all the time while the Agent runs, by `write()` and through mappings, also after they were copied.
fn static_changes_during_the_copy() {
    const FILES: usize = 40;
    const SIZE: usize = 1 << 20;
    let mut system = System::with_static();
    let _registry = Registry::with("r1");
    let name = |n: usize| format!("var/cache/netdata/dbengine/{n}");
    let mut files = Vec::new();
    for n in 0..FILES {
        write(there(&name(n)), vec![0; SIZE], 0o640);
        let file = File::options()
            .read(true)
            .write(true)
            .open(there(&name(n)))
            .unwrap();
        // SAFETY: the file has this size and stays.
        let map = unsafe {
            let access = libc::PROT_READ | libc::PROT_WRITE;
            let none = std::ptr::null_mut();
            libc::mmap(none, SIZE, access, libc::MAP_SHARED, file.as_raw_fd(), 0)
        };
        assert_ne!(map, libc::MAP_FAILED);
        files.push((file, map as usize));
    }
    // Some rest for good.
    for n in 0..10 {
        write(
            there(&format!("var/lib/netdata/rests/{n}")),
            vec![9; SIZE],
            0o640,
        );
    }
    // The Agent deletes this one when it ends.
    write(there("var/cache/netdata/gone"), "x", 0o640);
    let end = "    kill $pid\n    rm -f /opt/netdata/var/cache/netdata/gone\n";
    write(SYSTEMCTL, SYSTEMD.replace("    kill $pid\n", end), 0o755);
    std::thread::sleep(Duration::from_millis(200));
    let done = AtomicBool::new(false);
    let changes = std::thread::scope(|scope| {
        let writer = scope.spawn(|| {
            let mut changes = 0_usize;
            // As the threads of an Agent, it ends with it.
            while !static_agents().is_empty() && !done.load(Ordering::Relaxed) {
                changes += 1;
                let (file, map) = &files[changes * 7 % FILES];
                let value = [changes as u8, (changes >> 8) as u8];
                if changes.is_multiple_of(2) {
                    file.write_at(&value, 100).unwrap();
                } else {
                    // SAFETY: both are in the mapping.
                    unsafe { ((*map + 5000) as *mut [u8; 2]).write_volatile(value) };
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            changes
        });
        let output = nd(&["migrate"]);
        done.store(true, Ordering::Relaxed);
        let output = output.is(0, &["while the earlier Agent runs", "complete"]);
        let ahead = output
            .text
            .lines()
            .find(|line| line.contains("MiB of the state while"));
        println!("  {}", ahead.unwrap());
        assert!(!ahead.unwrap().contains("Copied 0 MiB"));
        writer.join().unwrap()
    });
    println!("  {changes} changes");
    for n in 0..FILES {
        let [old, new] =
            [there(&name(n)), format!("/{}", name(n))].map(|path| fs::read(path).unwrap());
        assert!(old == new, "file {n} is not the last one");
    }
    assert!(!exists(there("var/cache/netdata/gone")) && !exists("/var/cache/netdata/gone"));
    system.is_complete("v2.14.0");
}

fn static_returns_after_a_failure() {
    // Somebody starts the earlier Agent beside the migration.
    let mut system = System::with_static();
    let _registry = Registry::with("r1");
    change_times(&[("rest", 3_600_000)]);
    let script = SYSTEMD.replace(
        "    kill $pid\n",
        "    kill $pid\n    ([ -e $unit/once ] || { while [ ! -e /var/lib/netdata/registry/netdata.public.unique.id ]; do :; done; touch $unit/once; exec setsid /opt/netdata/bin/netdata; }) > /dev/null 2>&1 &\n",
    );
    write(SYSTEMCTL, script, 0o755);
    write(there("var/log/netdata/large"), vec![1; 50 << 20], 0o644);
    nd(&["migrate"]).is(1, &["started the Agent of the static installation again"]);
    // Beside that one, there is that of the unit.
    assert_eq!((static_agents().len(), services().len()), (2, 0));
    assert_eq!((text(KEPT), count("start")), (KEPT_UNIT.into(), 0));
    assert!(!exists(format!("{DROP_INS}/zz-nd-manager.conf")));
    write(there("var/lib/netdata/later"), "later", 0o644);
    nd(&["migrate"]).is(0, &["complete"]);
    system.is_complete("v2.14.0");
    // What the Agent wrote after the first copy came too.
    assert_eq!(text("/var/lib/netdata/later"), "later");

    // One attempt was killed after the stop, and the next one fails. Or the Agent runs, but somebody started it by hand.
    drop(system);
    for (was_killed, how) in [(true, "failed"), (false, "failed"), (false, "waits")] {
        reset();
        let mut system = System::with_static();
        let _registry = Registry::with("r1");
        if was_killed {
            system.end_old();
            write(PROGRESS, r#"{"format": 1, "was_active": true}"#, 0o600);
            write(format!("{STATE}/before"), "copying /opt/netdata\n", 0o644);
        } else {
            fs::remove_file(format!("{UNIT}/pid")).unwrap();
        }
        write(format!("{UNIT}/broken"), how, 0o644);
        nd(&["migrate"]).is(1, &["does not start", "The earlier Agent runs again"]);
        static_goes_on();
    }
}

fn static_returns_if_the_new_does_not_start() {
    let mut system = System::with_static();
    let registry = Registry::with("r1");
    write(format!("{UNIT}/broken"), "failed", 0o644);
    // The new service needs a correction that the earlier Agent must not get.
    system.properties("Type=forking");
    nd(&["migrate"]).is(1, &["does not start", "The earlier Agent runs again"]);
    static_goes_on();
    assert!(!exists(DROP_INS));
    assert!(text(there("etc/netdata/netdata.conf")).contains("\n lib ="));
    let status = status();
    assert!(
        status["migration"]["error"]
            .as_str()
            .unwrap()
            .contains("Job failed")
    );
    // The next attempt looks first whether there is a fix.
    registry.publish("stable", "r3");
    fs::remove_file(format!("{UNIT}/broken")).unwrap();
    fs::remove_file(there("var/log/netdata/error.log")).unwrap();
    nd(&["migrate"]).is(0, &["complete"]);
    system.is_complete("v2.14.2");
    // It is not in the original any more.
    assert!(!exists("/var/log/netdata/error.log"));
    assert!(exists(there(".moved-to-nd-manager")));
}

/// The new service does not start, and the way back can end at each step too. The unit of the earlier Agent is never lost.
fn static_returns_dies_anywhere() {
    let registry = Registry::with("r1");
    let broken = format!("{UNIT}/broken");
    let new = || {
        reset();
        let system = System::with_static();
        registry.configure("");
        write(&broken, "failed", 0o644);
        system
    };
    let is_right = |output: Output| {
        output.is(1, &["does not start", "The earlier Agent runs again"]);
        static_goes_on();
    };
    let system = new();
    is_right(finish(traced(usize::MAX, &["migrate"])));
    drop(system);
    let steps = text(LOG);
    let first = steps
        .lines()
        .position(|step| step.contains("/unused-copy.new"));
    let first = first.expect("the unit is noted");
    for number in (first..).step_by(stride().min(3)) {
        let mut system = new();
        let output = finish(traced(number, &["migrate"]));
        if output.code != KILLED {
            is_right(output);
            assert!(number > first + 60, "{number}");
            println!("  {} steps", number - first);
            return;
        }
        let last = text(LOG).lines().last().unwrap().to_owned();
        println!("  {number}: {last}");
        if number % 2 == 1 {
            system.restart();
            systemctl(&["daemon-reload"]);
            systemctl(&["start", "netdata.service"]);
        }
        is_right(nd(&["migrate"]));
        fs::remove_file(&broken).unwrap();
        nd(&["migrate"]).is(0, &["complete"]);
        system.is_complete("v2.14.0");
    }
}

/// The first attempt has stopped and started it, but the next one asks again whether it is on.
fn static_that_is_off_meanwhile_stays_off() {
    let system = System::with_static();
    let _registry = Registry::with("r1");
    write(format!("{UNIT}/broken"), "waits", 0o644);
    nd(&["migrate"]).is(1, &["does not start", "The earlier Agent runs again"]);
    static_goes_on();
    assert!(!exists(format!("{UNIT}/waits")));
    fs::remove_file(format!("{UNIT}/broken")).unwrap();
    systemctl(&["stop"]);
    system.properties("UnitFileState=disabled");
    system.calls();
    nd(&["migrate"]).is(0, &["The service is off, as before", "complete"]);
    let calls = system.calls();
    assert!(
        !calls.iter().any(|call| call.starts_with("start")),
        "{calls:?}"
    );
    assert_eq!((services().len(), static_agents().len()), (0, 0));
}

/// The Agent goes on with a directory that is there, but not in its usual place.
fn static_with_a_directory_in_use() {
    let mut system = System::with_static();
    let _registry = Registry::with("r1");
    let conf = there("etc/netdata/netdata.conf");
    let line = "[directories]\n\tcache = /opt/netdata/large";
    write(&conf, format!("{}\n{line}\n", text(&conf)), 0o644);
    let output = nd(&["migrate"]).is(
        0,
        &["Look at '[directories] cache'", "Before you delete it"],
    );
    assert!(!output.text.contains("rm -rf"), "{}", output.text);
    system.is_complete("v2.14.0");
}

/// What a setuid plugin wrote, at any depth.
fn files_of_setuid_plugins() {
    let owner = |path: &str| fs::metadata(path).unwrap().uid();
    for is_static in [false, true] {
        reset();
        let (mut system, top) = match is_static {
            true => (System::with_static(), STATIC),
            false => (System::with_packages("netdata"), ""),
        };
        let _registry = Registry::with("r1");
        let files = [
            "cache/netdata/of-root/file",
            "log/netdata/traps/job/journal",
        ];
        for file in files {
            write(format!("{top}/var/{file}"), "x", 0o600);
        }
        nd(&["migrate"]).is(0, &["complete"]);
        system.is_complete("v2.14.0");
        for file in files {
            assert_eq!(owner(&format!("/var/{file}")), NETDATA, "{file}");
        }
    }
}

/// Each attempt is a time without an Agent, and what prevented the last one is probably still there.
fn static_is_not_stopped_often() {
    let mut system = System::with_static();
    let _registry = Registry::with("r1");
    write(format!("{UNIT}/broken"), "failed", 0o644);
    change_times(&[
        ("first_retry", 50),
        ("longest_first_retry", 4000),
        ("held", 5000),
    ]);
    let stops = || {
        let calls = fs::read_to_string(format!("{UNIT}/log")).unwrap_or_default();
        calls
            .lines()
            .filter(|call| call.starts_with("stop"))
            .count()
    };
    let mut command = Service::of(part(&["nd-manager", "migrate", "--unattended"]));
    let mut times = Vec::new();
    // The second stop of an attempt is for the new service.
    for number in 1..=3 {
        wait_for("the earlier Agent to stop", || stops() == 2 * number - 1);
        times.push(Instant::now());
    }
    assert!(times[1] - times[0] >= Duration::from_millis(3900));
    assert!(times[2] - times[1] >= Duration::from_millis(4900));
    // Nobody has to wait for that.
    wait_for("the return", || static_agents().len() == 1);
    fs::remove_file(format!("{UNIT}/broken")).unwrap();
    wait_for("the end of the attempt", || nd(&["migrate"]).code == 0);
    assert!(command.end().success());
    system.is_complete("v2.14.0");
}

/// The migration ended after the copy, but before it changed the unit, and the system started again.
fn static_started_again_after_the_copy() {
    let mut system = System::with_static();
    let _registry = Registry::with("r1");
    write("/var/lib/netdata/registry/other", "a copy", 0o644);
    write(format!("{STATE}/before"), "copied /opt/netdata\n", 0o644);
    nd(&["migrate"]).is(0, &["complete"]);
    system.is_complete("v2.14.0");
    state_is_here();
    assert!(!exists("/var/lib/netdata/registry/other"));

    // Or after that, and somebody has deleted the static installation.
    reset();
    drop(system);
    let mut system = System::with_static();
    let _registry = Registry::with("r1");
    system.end_old();
    fs::remove_dir_all(STATIC).unwrap();
    fs::remove_file(KEPT).unwrap();
    systemctl(&["daemon-reload"]);
    write(format!("/{ID_FILE}"), ID, 0o644);
    write(format!("{STATE}/before"), "copied /opt/netdata\n", 0o644);
    nd(&["migrate"]).is(0, &["complete"]);
    system.is_complete("v2.14.0");
}

/// The service runs the earlier Agent itself until its state is copied.
fn static_without_systemd() {
    let mut system = System::with_static();
    system.end_old();
    fs::remove_dir_all("/run/systemd").unwrap();
    fs::remove_file(SYSTEMCTL).unwrap();
    fs::remove_file(KEPT).unwrap();
    let registry = Registry::with("r1");
    registry.judge(|_| Fate::Status(503));
    let service = Service::start();
    wait_for("the earlier Agent", || static_agents().len() == 1);
    // SAFETY: kill() has no memory effects.
    unsafe { libc::kill(static_agents()[0], libc::SIGKILL) };
    let before = static_agents();
    wait_for("it to start again", || {
        let now = static_agents();
        now.len() == 1 && now != before
    });
    // It ends with the service, also if it cannot do that itself.
    // SAFETY: as above.
    unsafe { libc::kill(static_agents()[0], libc::SIGSTOP) };
    service.stop();
    assert!(static_agents().is_empty());
    let service = Service::start();
    wait_for("the earlier Agent", || static_agents().len() == 1);
    registry.be_good();
    wait_for("the end of the migration", || {
        !exists(format!("{STATE}/before"))
    });
    system.is_complete("v2.14.0");
    state_is_here();
    std::thread::sleep(Duration::from_millis(500));
    assert!(static_agents().is_empty());
    service.stop();

    // One that somebody else started is not doubled.
    reset();
    let mut system = System::with_static();
    fs::remove_dir_all("/run/systemd").unwrap();
    let registry = Registry::with("r1");
    registry.judge(|_| Fate::Status(503));
    let service = Service::start();
    std::thread::sleep(Duration::from_millis(700));
    assert!(system.old_runs() && static_agents().len() == 1);
    service.stop();
    assert!(system.old_runs());
}

/// In a container without CAP_SYS_PTRACE, /proc does not tell root what program another user runs.
fn static_that_root_may_not_look_at() {
    let program = there("bin/srv/netdata");
    let as_its_user = || {
        let mut system = System::with_static();
        system.end_old();
        system.start_old_as(NETDATA, &program);
        // No service manager knows it.
        fs::remove_file(format!("{UNIT}/pid")).unwrap();
        assert!(static_agents().is_empty(), "this run has the capability");
        system
    };
    let mut system = as_its_user();
    let registry = Registry::with("r1");
    // Anybody can take its name.
    let mut other = std::process::Command::new(sleeper().0);
    other.arg0(&program).args(sleeper().1.split(' '));
    let mut other = other.uid(daemon().0).gid(daemon().1).spawn().unwrap();
    nd(&["migrate"]).is(0, &["Stopping the Agent of the static", "complete"]);
    assert!(!system.old_runs());
    assert!(other.try_wait().unwrap().is_none());
    other.kill().unwrap();
    other.wait().unwrap();
    system.is_complete("v2.14.0");
    state_is_here();
    drop((system, registry));

    // It is not doubled either.
    reset();
    let mut system = as_its_user();
    fs::remove_dir_all("/run/systemd").unwrap();
    let registry = Registry::with("r1");
    registry.judge(|_| Fate::Status(503));
    let service = Service::start();
    std::thread::sleep(Duration::from_millis(700));
    assert!(system.old_runs() && static_agents().is_empty());
    service.stop();
    assert!(system.old_runs());
}

fn static_in_the_same_directory() {
    let mut system = System::with_static();
    let _registry = Registry::with("r1");
    let old = there("var/lib/netdata");
    fs::remove_dir_all("/var/lib/netdata").unwrap();
    fs::rename(&old, "/var/lib/netdata").unwrap();
    symlink("/var/lib/netdata", &old).unwrap();
    write("/var/lib/netdata/mine", "mine", 0o644);
    let output = nd(&["migrate"]).is(0, &["complete"]);
    assert!(
        !output.text.contains("to /var/lib/netdata\n"),
        "{}",
        output.text
    );
    system.is_complete("v2.14.0");
    assert_eq!(text("/var/lib/netdata/mine"), "mine");
    assert_eq!(text(format!("/{ID_FILE}")), ID);
    assert!(!exists("/var/lib/netdata.before-migration"));
}

/// Neither what was copied ahead takes room twice, nor what an earlier attempt left.
fn static_needs_room_once() {
    let mut system = System::with_static();
    let _registry = Registry::with("r1");
    link_state_to_small_disk();
    write(format!("{STATE}/before"), "copying /opt/netdata\n", 0o644);
    write("/var/lib/netdata/half", vec![1; 100 << 20], 0o644);
    write(there("var/log/netdata/first"), "x", 0o644);
    write(there("var/cache/netdata/large"), vec![1; 100 << 20], 0o644);
    std::thread::sleep(Duration::from_millis(200));
    nd(&["migrate"]).is(0, &["Copied 100 MiB of the state while", "complete"]);
    system.is_complete("v2.14.0");
}

/// The room was enough when the migration began.
fn static_grows_during_the_download() {
    let mut system = System::with_static();
    let registry = Registry::with("r1");
    link_state_to_small_disk();
    registry.judge(|_| {
        let large = "/opt/netdata/var/cache/netdata/large";
        if !exists(large) {
            write(large, vec![1; 190 << 20], 0o644);
        }
        Fate::Answer
    });
    change_times(&[("rest", 3_600_000)]);
    nd(&["migrate"]).is(1, &["needs", "MiB", "are free"]);
    assert!(system.old_runs() && system.calls().is_empty());
    assert_eq!(active(), "v2.14.0");
    fs::remove_file(there("var/cache/netdata/large")).unwrap();
    registry.be_good();
    nd(&["migrate"]).is(0, &["complete"]);
    system.is_complete("v2.14.0");
}

/// Both are there. The list says which one ran, and nothing of the other one is touched.
fn static_beside_packages() {
    let mut system = System::with_static();
    let _registry = Registry::with("r1");
    write(
        format!("{STATE}/before"),
        "netdata 2.10.0\nstatic /opt/netdata\n",
        0o644,
    );
    nd(&["status"]).is(0, &["Not in use", "packages of version 2.10.0"]);
    nd(&["migrate"]).is(
        0,
        &[
            "Taking over the static installation",
            "Nothing is taken over from packages of version 2.10.0",
        ],
    );
    system.is_complete("v2.14.0");
    state_is_here();

    reset();
    drop(system);
    let mut system = System::with_static();
    system.end_old();
    system.start_old(sleeper().0);
    let _registry = Registry::with("r1");
    system.packages("netdata");
    fs::remove_file(KEPT).unwrap();
    systemctl(&["daemon-reload"]);
    write(format!("/{ID_FILE}"), "of the packages", 0o644);
    write(
        format!("{STATE}/before"),
        "netdata 2.13.1\nbeside /opt/netdata\n",
        0o644,
    );
    nd(&["status"]).is(0, &["Not in use", "a static installation in /opt/netdata"]);
    nd(&["migrate"]).is(
        0,
        &[
            "Taking over the packages of version 2.13.1",
            "Nothing is taken over from a static installation",
        ],
    );
    system.is_complete("v2.14.0");
    assert_eq!(text(format!("/{ID_FILE}")), "of the packages");
    assert_eq!(text(there(ID_FILE)), ID);
}

fn static_leaves_no_privileges() {
    let mut system = System::with_static();
    let _registry = Registry::with("r1");
    let mode = |path: &str| fs::metadata(path).unwrap().mode() & 0o7777;
    let plugin = there("usr/libexec/netdata/plugins.d/apps.plugin");
    let group = there("usr/libexec/netdata/plugins.d/group");
    let capable = there("usr/libexec/netdata/plugins.d/capable");
    let shared = there("shared/setuid");
    let state = there("var/lib/netdata/setuid");
    for path in [&plugin, &shared, &state] {
        write(path, "x", 0o4750);
    }
    write(&group, "x", 0o2755);
    write(&capable, "x", 0o755);
    // cap_net_raw+ep, version 2.
    let value: [u8; 20] = [1, 0, 0, 2, 0, 32, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
    let path = std::ffi::CString::new(capable.as_str()).unwrap();
    let name = c"security.capability".as_ptr();
    // SAFETY: all are valid for the call.
    let set = |size| unsafe { libc::setxattr(path.as_ptr(), name, value.as_ptr().cast(), size, 0) };
    let has_capabilities = set(value.len()) == 0;
    if !has_capabilities {
        println!("  file capabilities are not tested here");
    }
    fs::set_permissions(there("shared"), Permissions::from_mode(0o777)).unwrap();
    // What is outside may have a name in there.
    write("/opt/outside/setuid", "x", 0o4755);
    symlink("/opt/outside", there("outside")).unwrap();
    symlink("/opt/outside/setuid", there("usr/link")).unwrap();
    let number = 2 + usize::from(has_capabilities);
    nd(&["migrate"]).is(
        0,
        &[
            &format!("Took the rights of root from {number} programs"),
            "Look at /opt/netdata/shared/setuid",
        ],
    );
    system.is_complete("v2.14.0");
    assert_eq!(
        (mode(&plugin), mode(&group), mode(&shared)),
        (0o750, 0o755, 0o4750)
    );
    assert_eq!(mode("/opt/outside/setuid"), 0o4755);
    // SAFETY: the strings are valid, and no buffer is given.
    let size = unsafe { libc::getxattr(path.as_ptr(), name, std::ptr::null_mut(), 0) };
    assert!(size <= 0);
}

fn service_that_does_not_stop() {
    let script = SYSTEMD.replace("    kill $pid\n", "    echo 'Job canceled' >&2; exit 1\n");
    for is_static in [false, true] {
        reset();
        let mut system = match is_static {
            true => System::with_static(),
            false => System::with_packages("netdata"),
        };
        let _registry = Registry::with("r1");
        write(SYSTEMCTL, &script, 0o755);
        nd(&["migrate"]).is(1, &["Job canceled"]);
        assert!(system.old_runs(), "{is_static}");
        let calls = system.calls();
        let has_started = calls.iter().any(|call| call.starts_with("start"));
        // The return to the static one asks for it, in case that it has ended.
        assert_eq!(has_started, is_static, "{calls:?}");
        assert_eq!((services().len(), count("start")), (0, 0));
        write(SYSTEMCTL, SYSTEMD, 0o755);
        nd(&["migrate"]).is(0, &["complete"]);
        system.is_complete("v2.14.0");
    }
}

/// A failed start is no start that somebody ended.
fn service_that_does_not_start() {
    let mut system = System::with_packages("netdata");
    let _registry = Registry::with("r1");
    let broken = format!("{UNIT}/broken");
    // A unit whose dependency fails is not 'failed' itself.
    for how in ["failed", "dependency", "failed"] {
        write(&broken, how, 0o644);
        nd(&["migrate"]).is(5, &["the service does not start: ", "Job failed"]);
    }
    // It starts, and ends a moment later.
    write(&broken, "later", 0o644);
    for _ in 0..2 {
        nd(&["migrate"]).is(
            5,
            &["Starting the new Agent", "does not start: it has failed"],
        );
    }
    fs::remove_file(&broken).unwrap();
    nd(&["migrate"]).is(0, &["Starting the new Agent", "complete"]);
    system.is_complete("v2.14.0");
}

/// No release can run there, so nothing is downloaded, and the earlier Agent goes on.
fn special_noexec_migrate() {
    let mut system = System::with_static();
    let registry = Registry::with("r1");
    nd(&["migrate", "--unattended"]).is(3, &["noexec"]);
    nd(&["status"]).is(0, &["not complete", "has given up", "noexec"]);
    assert!(system.old_runs() && system.calls().is_empty());
    assert!(registry.log().is_empty());
    assert_eq!(active(), "");
}

/// Killed right after the stop, of a service that ran and was not enabled.
fn service_off_after_a_crash() {
    for is_static in [false, true] {
        reset();
        let mut system = match is_static {
            true => System::with_static(),
            false => System::with_packages("netdata"),
        };
        system.properties("UnitFileState=disabled");
        let _registry = Registry::with("r1");
        let script = SYSTEMD.replace(
            "    while runs; do sleep 0.02; done ;;",
            "    while runs; do sleep 0.02; done; kill -9 $PPID ;;",
        );
        write(SYSTEMCTL, script, 0o755);
        let output = nd(&["migrate"]);
        assert_ne!(output.code, 0, "{}", output.text);
        assert!(!system.old_runs());
        write(SYSTEMCTL, SYSTEMD, 0o755);
        nd(&["migrate"]).is(0, &["Starting the new Agent", "complete"]);
        system.is_complete("v2.14.0");
    }
}

fn migrate_unattended() {
    let unattended = || Service::of(part(&["nd-manager", "migrate", "--unattended"]));
    let error = |part: &str| {
        let migration = &status()["migration"];
        migration["error"]
            .as_str()
            .is_some_and(|error| error.contains(part))
    };
    // An attempt that runs, or has just written its error, still has the lock.
    let by_hand = || loop {
        let output = nd(&["migrate"]);
        if output.code != 6 {
            break output;
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    // Packages have no Agent to go back to, so nothing is final.
    let mut system = System::with_packages("netdata");
    let registry = Registry::with("r1");
    registry.configure("user: root");
    let mut command = unattended();
    wait_for("the refusal", || error("privileges of root"));
    std::thread::sleep(Duration::from_millis(700));
    assert!(command.is_running());
    let attempts = service_log().matches("The next attempt is in").count();
    assert!((2..10).contains(&attempts), "{attempts}");
    // Nobody else has to wait for it.
    by_hand().is(3, &["privileges of root"]);
    registry.judge(|_| Fate::Status(503));
    registry.configure("");
    wait_for("another failure", || error("503"));
    assert!(command.is_running());
    registry.be_good();
    assert!(command.end().success());
    system.is_complete("v2.14.0");

    // An administrator does not have to wait for a long pause, and neither does the end of it.
    reset();
    drop(system);
    let mut system = System::with_static();
    let registry = Registry::with("r1");
    registry.judge(|_| Fate::Status(503));
    change_times(&[("first_retry", 100_000), ("longest_first_retry", 100_000)]);
    let mut command = unattended();
    wait_for("a failure", || error("503"));
    registry.be_good();
    by_hand().is(0, &["complete"]);
    assert!(command.end().success());
    system.is_complete("v2.14.0");

    // The static Agent goes on, and only an administrator can help.
    reset();
    let system = System::with_static();
    let registry = Registry::with("r1");
    registry.configure("user: root");
    assert_eq!(unattended().end().code(), Some(3));
    static_goes_on();
    // Without a unit for that, it is not enough.
    fs::remove_file(KEPT).unwrap();
    systemctl(&["daemon-reload"]);
    change_times(&[("first_retry", 100_000), ("longest_first_retry", 100_000)]);
    let mut command = unattended();
    std::thread::sleep(Duration::from_millis(700));
    assert!(command.is_running());
    // Somebody removed the package.
    fs::remove_file(format!("{STATE}/before")).unwrap();
    assert!(command.end().success());
    drop(system);
}

fn migrate_names_plugins_of_users() {
    let mut system = System::with_packages("netdata");
    let _registry = Registry::with("r1");
    let plugins = "/usr/libexec/netdata/plugins.d";
    write(format!("{plugins}/mine.plugin"), "x", 0o755);
    write(format!("{plugins}/__pycache__/x.pyc"), "x", 0o644);
    symlink("/opt/outside", format!("{plugins}/dir")).unwrap();
    let output = nd(&["migrate"]).is(
        0,
        &[
            "Look at /usr/libexec/netdata/plugins.d/mine.plugin",
            "/etc/netdata/custom-plugins.d",
        ],
    );
    assert!(!output.text.contains("x.pyc"));
    system.is_complete("v2.14.0");

    reset();
    let mut system = System::with_static();
    let _registry = Registry::with("r1");
    for name in ["mine.plugin", "apps.plugin"] {
        write(
            there(&format!("usr/libexec/netdata/plugins.d/{name}")),
            "x",
            0o755,
        );
    }
    let manifest = ".\n./usr/libexec/netdata/plugins.d/apps.plugin\n";
    write(there("system/package-manifest"), manifest, 0o644);
    let output = nd(&["migrate"]).is(
        0,
        &["Look at /opt/netdata/usr/libexec/netdata/plugins.d/mine.plugin"],
    );
    assert!(
        !output
            .text
            .contains("Look at /opt/netdata/usr/libexec/netdata/plugins.d/apps")
    );
    system.is_complete("v2.14.0");
}

/// apt unpacks the empty packages first, so the list has their new version.
fn way_back_has_one_version() {
    let system = System::with_packages("netdata");
    let _registry = Registry::with("dies");
    write(
        format!("{STATE}/before"),
        "netdata 2.13.1\nnetdata-dashboard 3.0.0\nnetdata-dem-runtime 1.2.3\nnetdata-plugin-apps 3.0.0\nnetdata-user 2.13.1\n",
        0o644,
    );
    let output = nd(&["migrate"]).is(5, &["the new Agent fails"]);
    let back = match has_apt() {
        true => {
            "--allow-downgrades netdata=2.13.1 netdata-dashboard=2.13.1 netdata-plugin-apps=2.13.1 netdata-user=2.13.1"
        }
        false => "dnf downgrade netdata-2.13.1",
    };
    assert!(
        output.text.contains(back) && !output.text.contains("dem-runtime="),
        "{}",
        output.text
    );
    drop(system);
}

const GETENT: &str = "/usr/bin/getent";
const LDAP: u32 = 7777;

struct Getent(Option<Vec<u8>>);

impl Getent {
    /// Instead of that of the system, one that knows a user of a directory service.
    fn new() -> Self {
        let before = fs::read(GETENT).ok();
        write(
            GETENT,
            format!(
                "#!/bin/sh\n[ \"$(env | grep -cv '^PWD=\\|^SHLVL=\\|^_=')\" = 0 ] || exit 9\n[ -e /opt/t/unit/ldap ] || exit 2\ncase \"$*\" in\n'passwd remote') echo 'remote:*:{LDAP}:{LDAP}:R:/home/r:/bin/sh' ;;\n'initgroups remote') echo 'remote 7001 7002' ;;\n*) exit 2 ;;\nesac\n"
            ),
            0o755,
        );
        Getent(before)
    }
}

impl Drop for Getent {
    fn drop(&mut self) {
        match &self.0 {
            Some(before) => write(GETENT, before, 0o755),
            None => _ = fs::remove_file(GETENT),
        }
        let _ = fs::write("/etc/nsswitch.conf", "");
    }
}

fn user_of_a_directory_service() {
    let _getent = Getent::new();
    fs::write("/etc/nsswitch.conf", "passwd: files\ngroup: files sss\n").unwrap();
    let mut system = System::with_packages("netdata");
    let registry = Registry::with("r1");
    registry.configure("user: remote");
    chown(home("agent"), Some(LDAP), Some(LDAP)).unwrap();
    // It starts later than this.
    nd(&["migrate"]).is(1, &["'remote' does not exist"]);
    assert!(system.old_runs());
    write(format!("{UNIT}/ldap"), "", 0o644);
    nd(&["migrate"]).is(0, &["complete"]);
    system.is_complete("v2.14.0");
    let process = |pid: &str| text(format!("/proc/{}/status", pid.trim()));
    let agent = process(&text(home("agent/pid")));
    assert!(
        agent.contains(&format!("\nUid:\t{LDAP}\t{LDAP}")),
        "{agent}"
    );
    let groups = agent
        .lines()
        .find(|line| line.starts_with("Groups:"))
        .unwrap();
    assert!(
        groups.contains("7001") && groups.contains("7002"),
        "{groups}"
    );

    // The service waits for it too, and this says nothing about the release.
    systemctl(&["stop", "netdata.service"]);
    fs::remove_file(format!("{UNIT}/ldap")).unwrap();
    let starts = count("start");
    systemctl(&["start", "netdata.service"]);
    wait_for("the problem", || {
        service_log().contains("the Agent has no user to run as")
    });
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!((services().len(), count("start")), (1, starts));
    assert!(status()["outcome"].is_null() || !status()["outcome"].to_string().contains("ails"));
    write(format!("{UNIT}/ldap"), "", 0o644);
    runs("v2.14.0");
}

/// `tmpfiles.d` of the earlier package gave them to 'netdata'.
fn directories_of_another_user() {
    let paths = ["/var/cache/netdata", "/var/lib/netdata", "/var/log/netdata"];
    let inner = ["/var/lib/netdata/registry", "/var/lib/netdata/cloud.d"];
    let owner = |path: &str| fs::metadata(path).unwrap().uid();
    let system = System::new();
    let registry = Registry::empty();
    registry.publish("v2.14.0", "r1");
    registry.configure("user: daemon");
    let (daemon, group) = daemon();
    chown(home("agent"), Some(daemon), Some(group)).unwrap();
    update("r1").is(0, &[]);
    fs::create_dir("/var/lib/netdata/registry").unwrap();
    for (path, uid) in [
        (paths[0], NETDATA),
        (paths[1], 0),
        (paths[2], NETDATA),
        (inner[0], NETDATA),
    ] {
        chown(path, Some(uid), Some(uid)).unwrap();
    }
    let metrics = format!("{}/metrics", paths[0]);
    write(&metrics, "x", 0o600);
    chown(&metrics, Some(NETDATA), Some(NETDATA)).unwrap();
    let service = Service::with("v2.14.0");
    for path in paths.iter().chain(&inner) {
        assert_eq!(owner(path), daemon, "{path}");
    }
    assert_eq!(owner(&metrics), daemon, "{metrics}");
    service.stop();
    // Somebody chose this one, and the Agent can write there.
    chown(paths[2], Some(NOBODY), Some(group)).unwrap();
    fs::set_permissions(paths[2], Permissions::from_mode(0o775)).unwrap();
    // The user of the Agent can put a link there.
    write("/opt/outside/registry/file", "x", 0o600);
    fs::remove_dir_all(inner[0]).unwrap();
    symlink("/opt/outside/registry", inner[0]).unwrap();
    chown("/opt/outside/registry", Some(0), Some(0)).unwrap();
    let service = Service::with("v2.14.0");
    assert_eq!(owner(paths[2]), NOBODY);
    assert_eq!(
        (
            owner("/opt/outside/registry"),
            owner("/opt/outside/registry/file")
        ),
        (0, 0)
    );
    service.stop();
    // Here it cannot, and today's Agent takes it over too.
    fs::set_permissions(paths[2], Permissions::from_mode(0o755)).unwrap();
    Service::with("v2.14.0").stop();
    assert_eq!(owner(paths[2]), daemon, "{}", service_log());

    // Only a link that root made, in a directory of root, leads to a directory.
    let (data, theirs) = ("/opt/outside/data/lib", "/opt/outside/theirs");
    let private = "/opt/outside/private";
    let lib = paths[1];
    for path in [data, theirs, private] {
        fs::create_dir_all(path).unwrap();
        chown(path, Some(0), Some(0)).unwrap();
    }
    fs::rename(lib, "/var/lib/moved").unwrap();
    symlink(data, lib).unwrap();
    Service::with("v2.14.0").stop();
    assert_eq!(owner(data), daemon);
    fs::remove_file(lib).unwrap();
    chown(theirs, Some(daemon), Some(group)).unwrap();
    // Its own directory is not theirs, but they can put another one in its place.
    fs::create_dir(format!("{theirs}/of-root")).unwrap();
    symlink(private, format!("{theirs}/of-root/lib")).unwrap();
    symlink(format!("{theirs}/of-root/lib"), lib).unwrap();
    Service::with("v2.14.0").stop();
    assert_eq!(owner(private), 0, "{}", service_log());
    assert!(!exists(format!("{private}/registry")));
    assert!(service_log().contains("lib' is a link, and users other than root"));
    fs::remove_file(lib).unwrap();
    fs::rename("/var/lib/moved", lib).unwrap();
    drop(system);
}

/// Whoever can change a directory above the state of the static installation could have any directory of root copied.
fn static_state_behind_a_link_of_others() {
    let system = System::with_static();
    let _registry = Registry::with("r1");
    let (theirs, private) = ("/opt/outside/theirs", "/opt/outside/private");
    let lib = "/opt/netdata/var/lib/netdata";
    for path in [theirs, private] {
        fs::create_dir_all(path).unwrap();
        chown(path, Some(0), Some(0)).unwrap();
    }
    write(format!("{private}/secret"), "x", 0o600);
    fs::rename(lib, "/opt/netdata/var/lib/moved").unwrap();
    chown(theirs, Some(NETDATA), Some(NETDATA)).unwrap();
    symlink(private, format!("{theirs}/lib")).unwrap();
    symlink(format!("{theirs}/lib"), lib).unwrap();
    nd(&["migrate"]).is(1, &["is a link, and users other than root"]);
    assert!(!exists("/var/lib/netdata/secret"));
    fs::remove_file(lib).unwrap();
    symlink("netdata", lib).unwrap();
    nd(&["migrate"]).is(1, &["os error 40"]);
    // One that only root can change is followed.
    fs::remove_file(lib).unwrap();
    symlink("moved", lib).unwrap();
    nd(&["migrate"]).is(0, &["complete"]);
    drop(system);
}
