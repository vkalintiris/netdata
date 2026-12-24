// SPDX-License-Identifier: GPL-3.0-or-later

//! `nd-manager migrate`, with a systemd that is a script, and an earlier Agent that only waits.

use super::Test;
use super::commands::fill_disk_until;
use super::crashes::{LOG, stride, traced};
use super::registry::{Fate, Registry};
use super::releases::layout;
use super::stuck::{eager, record, supervise, works};
use super::system::*;
use super::trace::KILLED;
use serde_json::Value;
use std::ffi::CString;
use std::fs::{self, Permissions};
use std::os::unix::fs::{MetadataExt, PermissionsExt, chown, lchown, symlink};
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Child, Command};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

pub const TESTS: &[Test] = &[
    ("migrate_nothing", migrate_nothing),
    ("migrate_packages", migrate_packages),
    ("migrate_decides_the_updates", migrate_decides_the_updates),
    ("migrate_leaves_a_service_off", migrate_leaves_a_service_off),
    ("migrate_waits_for_a_registry", migrate_waits_for_a_registry),
    ("migrate_twice", migrate_twice),
    (
        "migrate_beside_an_administrator",
        migrate_beside_an_administrator,
    ),
    (
        "migrate_to_an_agent_that_fails",
        migrate_to_an_agent_that_fails,
    ),
    ("migrate_then_a_fix", migrate_then_a_fix),
    ("migrate_without_systemd", migrate_without_systemd),
    ("migrate_after_a_restart", migrate_after_a_restart),
    ("migrate_keeps_the_user", migrate_keeps_the_user),
    ("migrate_settings_of_root", migrate_settings_of_root),
    ("migrate_corrects_the_unit", migrate_corrects_the_unit),
    (
        "migrate_corrects_netdata_conf",
        migrate_corrects_netdata_conf,
    ),
    ("migrate_with_a_strange_list", migrate_with_a_strange_list),
    ("migrate_a_static_agent", migrate_a_static_agent),
    (
        "migrate_a_static_agent_that_stays",
        migrate_a_static_agent_that_stays,
    ),
    ("migrate_needs_room", migrate_needs_room),
    ("migrate_fills_the_disk", migrate_fills_the_disk),
    (
        "migrate_makes_room_for_the_state",
        migrate_makes_room_for_the_state,
    ),
    ("migrate_hostile_state", migrate_hostile_state),
    ("migrate_state_that_changes", migrate_state_that_changes),
    ("migrate_another_identity", migrate_another_identity),
    ("migrate_dies_anywhere", migrate_dies_anywhere),
    (
        "migrate_a_static_agent_dies_anywhere",
        migrate_a_static_agent_dies_anywhere,
    ),
    ("updates_follow_the_package", updates_follow_the_package),
];

pub const UNIT: &str = "/opt/t/unit";
pub const SYSTEMCTL: &str = "/usr/bin/systemctl";
const UPDATER: &str = "/usr/libexec/netdata/netdata-updater.sh";
const GUARD: &str = "/run/systemd/system/netdata.service.d/netdata-migrate.conf";
pub const DROP_INS: &str = "/etc/systemd/system/netdata.service.d";
pub const STATIC: &str = "/opt/netdata";
pub const ID: &str = "11111111-2222-3333-4444-555555555555";
pub const ID_FILE: &str = "var/lib/netdata/registry/netdata.public.unique.id";
const SECRET: &str = "nobody may read this";

/// The unit of the static installation, where the scripts of the package keep it.
pub const KEPT: &str = "/etc/systemd/system/netdata.service";
pub const KEPT_UNIT: &str = "# Kept by the package of nd-manager: x\n[Service]\nExecStart=/opt/netdata/bin/netdata -P /run/netdata/netdata.pid -D\n";

/// Has the service in the process of the file 'pid'. Reads units and drop-ins only at a reload, as systemd does.
pub const SYSTEMD: &str = r#"#!/bin/sh
unit=/opt/t/unit
kept=/etc/systemd/system/netdata.service
drop_ins=/etc/systemd/system/netdata.service.d
guard=/run/systemd/system/netdata.service.d/netdata-migrate.conf
runs() { pid=$(cat $unit/pid 2>/dev/null) && kill -0 "$pid" 2>/dev/null && ! grep -q '^State:.Z' /proc/$pid/status; }
[ "$1" = show ] || echo "$*" >> $unit/log
case $1 in
  show)
    cat $unit/properties $unit/fragment $unit/loaded 2>/dev/null
    if runs; then echo ActiveState=active
    elif [ -e $unit/waits ]; then echo ActiveState=activating; echo SubState=auto-restart
    elif [ -e $unit/failed ]; then echo ActiveState=failed; else echo ActiveState=inactive; fi ;;
  daemon-reload)
    cat $drop_ins/*.conf 2>/dev/null | grep -v '^#\|^\[' > $unit/loaded
    rm -f $unit/fragment
    program=$(sed -n 's/^ExecStart=\([^ ]*\).*/\1/p' $kept 2> /dev/null)
    [ -z "$program" ] || printf '%s\n' FragmentPath=$kept "ExecStart={ path=$program ; argv[]=$program -D ; ignore_errors=no ; }" > $unit/fragment
    [ ! -e $guard ] || echo guarded >> $unit/log ;;
  stop)
    rm -f $unit/waits
    runs || exit 0
    kill $pid
    while runs; do sleep 0.02; done ;;
  start)
    if [ -e $guard ]; then echo 'Operation refused' >&2; exit 1; fi
    runs && exit 0
    rm -f $unit/failed $unit/waits
    if [ -e $unit/fragment ] && ! grep -q ExecStart= $unit/loaded; then
      setsid /opt/netdata/bin/netdata < /dev/null >> /opt/t/service.log 2>&1 &
    else
      case $(cat $unit/broken 2> /dev/null) in
        failed) touch $unit/failed; echo 'Job failed' >&2; exit 1 ;;
        dependency) echo 'Job failed' >&2; exit 1 ;;
        # The unit has Restart=on-failure.
        waits) touch $unit/waits; echo 'Job failed' >&2; exit 1 ;;
        later) touch $unit/failed; exit 0 ;;
      esac
      setsid /manager nd-manager run -D < /dev/null >> /opt/t/service.log 2>&1 &
    fi
    echo $! > $unit/pid
    sleep 0.3 ;;
esac
"#;

const JOB: &str = r#"#!/bin/sh
echo "$*" >> /opt/t/unit/updater
if [ "$1" = --auto-update-status ]; then cat /opt/t/unit/updates; fi
"#;

pub fn write(path: impl AsRef<Path>, text: impl AsRef<[u8]>, mode: u32) {
    let path = path.as_ref();
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
    fs::set_permissions(path, Permissions::from_mode(mode)).unwrap();
}

pub fn text(path: impl AsRef<Path>) -> String {
    fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.as_ref().display()))
}

pub fn exists(path: impl AsRef<Path>) -> bool {
    path.as_ref().symlink_metadata().is_ok()
}

/// A program that waits, with its arguments. In some distributions 'sleep' is a script for another one.
pub fn sleeper() -> (&'static str, &'static str) {
    if fs::read("/usr/bin/sleep").unwrap().starts_with(b"#!") {
        ("/usr/bin/coreutils", "--coreutils-prog=sleep 5432")
    } else {
        ("/usr/bin/sleep", "5432")
    }
}

/// The user 'daemon', whose numbers are not the same everywhere.
pub fn daemon() -> (u32, u32) {
    let users = text("/etc/passwd");
    let user = users.lines().find(|line| line.starts_with("daemon:"));
    let mut fields = user.unwrap().split(':').skip(2);
    let mut number = || fields.next().unwrap().parse().unwrap();
    (number(), number())
}

pub fn has_apt() -> bool {
    exists("/usr/bin/apt-get")
}

/// A system with an earlier installation. Its end cleans up, also after a failure.
pub struct System {
    old: Option<Child>,
}

impl System {
    pub fn new() -> Self {
        // A test may still have the one before.
        Self::end_service();
        Self::clean();
        for dir in [
            "/etc/netdata",
            "/var/lib/netdata",
            "/var/cache/netdata",
            "/var/log/netdata",
            UNIT,
        ] {
            fs::create_dir_all(dir).unwrap();
            fs::set_permissions(dir, Permissions::from_mode(0o755)).unwrap();
        }
        write(UPDATER, JOB, 0o755);
        write(
            "/opt/t/unit/updates",
            "netdata-updater: automatic updates of the package are off\n",
            0o644,
        );
        times(&[
            ("look", 100),
            ("trial", 100),
            ("first_retry", 100),
            ("longest_first_retry", 500),
            ("patience", 5000),
        ]);
        System { old: None }
    }

    /// One that systemd runs, with the earlier Agent of packages.
    fn with_systemd() -> Self {
        let mut system = Self::new();
        write(SYSTEMCTL, SYSTEMD, 0o755);
        fs::create_dir_all("/run/systemd/system").unwrap();
        system.properties("User=root\nType=notify\nLoadState=loaded\nUnitFileState=enabled\nDropInPaths=\n\
            FragmentPath=/usr/lib/systemd/system/netdata.service\nProtectSystem=full\nNeedDaemonReload=no\n\
            CapabilityBoundingSet=cap_kill cap_setgid cap_setuid cap_setpcap\n\
            ExecStart={ path=/usr/sbin/nd-manager ; argv[]=/usr/sbin/nd-manager run -D ; ignore_errors=no ; }");
        system.start_old(sleeper().0);
        system
    }

    pub fn with_packages(names: &str) -> Self {
        let system = Self::with_systemd();
        system.packages(names);
        system
    }

    pub fn packages(&self, names: &str) {
        let lines = names.split(' ').map(|name| format!("{name} 2.13.1\n"));
        write(format!("{STATE}/before"), lines.collect::<String>(), 0o644);
        if exists(SYSTEMCTL) {
            write(GUARD, "[Unit]\nRefuseManualStart=yes\n", 0o644);
        }
        write(format!("/{ID_FILE}"), ID, 0o644);
    }

    /// With the state of a real one: owners, a database that grows, and what does not belong there.
    pub fn with_static() -> Self {
        let mut system = Self::with_systemd();
        system.end_old();
        let program = Path::new(STATIC).join("bin/srv/netdata");
        fs::create_dir_all(program.parent().unwrap()).unwrap();
        let (sleep, arguments) = sleeper();
        fs::copy(sleep, &program).unwrap();
        write(
            format!("{STATIC}/bin/netdata"),
            format!("#!/bin/sh\nexec /opt/netdata/bin/srv/netdata {arguments}\n"),
            0o755,
        );
        write(KEPT, KEPT_UNIT, 0o644);
        let there = |path: &str| format!("{STATIC}/{path}");
        write(there(ID_FILE), ID, 0o644);
        write(there("var/lib/netdata/cloud.d/token"), SECRET, 0o600);
        write(
            there("var/cache/netdata/dbengine/metrics"),
            vec![7; 100_000],
            0o640,
        );
        write(there("var/log/netdata/error.log"), "old\n", 0o640);
        write(
            there("etc/netdata/health.d/mine.conf"),
            "alarm: mine\n",
            0o640,
        );
        write(
            there("etc/netdata/netdata.conf"),
            "[directories]\n lib = /opt/netdata/var/lib/netdata\n",
            0o644,
        );
        write(there("etc/netdata/edit-config"), "old", 0o755);
        symlink("../../usr/lib/netdata/conf.d", there("etc/netdata/orig")).unwrap();
        for dir in ["lib", "cache", "log"] {
            own(&there(&format!("var/{dir}/netdata")));
        }
        write("/etc/netdata/edit-config", "new", 0o755);
        write(format!("{STATE}/before"), "static /opt/netdata\n", 0o644);
        systemctl(&["daemon-reload"]);
        system.calls();
        system.start_old(program.to_str().unwrap());
        system
    }

    pub fn start_old(&mut self, program: &str) {
        self.start_old_as(0, program);
    }

    pub fn start_old_as(&mut self, user: u32, program: &str) {
        let mut command = Command::new(program);
        command.uid(user).gid(user);
        // SAFETY: setsid() may be called between fork and exec.
        unsafe {
            command.pre_exec(|| {
                libc::setsid();
                Ok(())
            })
        };
        let child = command.args(sleeper().1.split(' ')).spawn().unwrap();
        fs::write(format!("{UNIT}/pid"), child.id().to_string()).unwrap();
        self.old = Some(child);
    }

    /// Without a word to systemd.
    pub fn end_old(&mut self) {
        if let Some(mut child) = self.old.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
        let _ = fs::remove_file(format!("{UNIT}/pid"));
    }

    pub fn old_runs(&mut self) -> bool {
        self.old
            .as_mut()
            .is_some_and(|old| old.try_wait().unwrap().is_none())
    }

    /// Lines at the end count more.
    pub fn properties(&self, lines: &str) {
        let path = format!("{UNIT}/properties");
        let before = fs::read_to_string(&path).unwrap_or_default();
        fs::write(path, format!("{before}{lines}\n")).unwrap();
    }

    /// The daily job is on.
    fn updates_are_on(&self) {
        write(
            "/opt/t/unit/updates",
            "netdata-updater: automatic updates of the package are on (interval)\n",
            0o644,
        );
    }

    /// What systemd was asked for since the last call.
    pub fn calls(&self) -> Vec<String> {
        let path = format!("{UNIT}/log");
        let lines = fs::read_to_string(&path).unwrap_or_default();
        let _ = fs::remove_file(path);
        lines.lines().map(str::to_owned).collect()
    }

    /// Everything stops, and what is in /run is gone.
    pub fn restart(&mut self) {
        Self::end_service();
        self.end_old();
        empty(RUN);
        let _ = fs::remove_file(GUARD);
        self.calls();
    }

    fn end_service() {
        // SAFETY: kill() has no memory effects.
        services()
            .into_iter()
            .chain(processes_of(NETDATA))
            .chain(static_agents())
            .for_each(|pid| _ = unsafe { libc::kill(pid, libc::SIGKILL) });
        wait_for("the end of the service", || {
            services().is_empty() && static_agents().is_empty()
        });
        let _ = fs::remove_file(format!("{UNIT}/pid"));
    }

    #[track_caller]
    pub fn is_complete(&mut self, version: &str) {
        runs(version);
        assert!(!self.old_runs(), "the earlier Agent runs");
        assert!(static_agents().is_empty());
        assert!(!exists(KEPT));
        assert_eq!(count("overlap"), 0);
        for path in [
            &format!("{STATE}/before"),
            GUARD,
            &format!("{RUN}/migration.json"),
        ] {
            assert!(!exists(path), "{path}");
        }
        let status = status();
        assert_eq!(
            (&status["migration"], &status["problems"]),
            (&Value::Null, &serde_json::json!([]))
        );
    }

    fn clean() {
        for path in [
            "/etc/netdata",
            "/var/lib/netdata",
            "/var/cache/netdata",
            "/var/log/netdata",
            STATIC,
            UNIT,
            "/run/systemd",
            DROP_INS,
            KEPT,
            "/usr/libexec/netdata",
            "/opt/t/disk",
            "/opt/outside",
        ] {
            let removed = match fs::symlink_metadata(path) {
                Ok(meta) if meta.is_dir() => fs::remove_dir_all(path),
                Ok(_) => fs::remove_file(path),
                Err(_) => Ok(()),
            };
            removed.unwrap_or_else(|e| panic!("{path}: {e}"));
        }
        for dir in ["/var/lib", "/var/cache", "/var/log"] {
            for entry in fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                if path.to_str().unwrap().contains(".before-migration") {
                    fs::remove_dir_all(path).unwrap();
                }
            }
        }
        let _ = fs::remove_file(SYSTEMCTL);
    }
}

impl Drop for System {
    fn drop(&mut self) {
        Self::end_service();
        self.end_old();
        // A second panic would hide the first.
        let _ = std::panic::catch_unwind(Self::clean);
    }
}

fn components() -> Vec<String> {
    serde_json::from_value(status()["components"]["installed"].clone()).unwrap()
}

fn has(component: &str) -> bool {
    components().iter().any(|name| name == component)
}

fn processes() -> impl Iterator<Item = i32> {
    let entries = fs::read_dir("/proc").unwrap();
    entries.filter_map(|e| e.ok()?.file_name().to_str()?.parse::<i32>().ok())
}

/// The processes that the script started as the service.
pub fn services() -> Vec<i32> {
    let is_service = |pid: &i32| {
        let line = fs::read(format!("/proc/{pid}/cmdline")).unwrap_or_default();
        line.starts_with(b"/manager\0nd-manager\0run\0")
    };
    processes().filter(is_service).collect()
}

/// Whoever started them.
pub fn static_agents() -> Vec<i32> {
    let program = Path::new("/opt/netdata/bin/srv/netdata");
    let is_it = |pid: &i32| fs::read_link(format!("/proc/{pid}/exe")).is_ok_and(|p| p == program);
    processes().filter(is_it).collect()
}

pub fn systemctl(arguments: &[&str]) -> bool {
    let status = Command::new(SYSTEMCTL).args(arguments).status();
    status.unwrap().success()
}

/// Gives a directory and all that is in it to the user of the Agent.
fn own(path: &str) {
    lchown(path, Some(NETDATA), Some(NETDATA)).unwrap();
    if fs::symlink_metadata(path).unwrap().is_dir() {
        for entry in fs::read_dir(path).unwrap() {
            own(entry.unwrap().path().to_str().unwrap());
        }
    }
}

fn add_configuration(registry: &Registry) {
    let path = format!("{CONFIG}/config.yaml");
    let text = text(&path);
    let source = format!(
        "{{repository: '{}', plain_http: true}}",
        registry.repository()
    );
    fs::write(
        path,
        format!("{text}download:\n  sources:\n    - {source}\n"),
    )
    .unwrap();
}

fn migrate_nothing() {
    let mut system = System::with_systemd();
    nd(&["migrate"]).is(0, &["no earlier installation"]);
    assert!(system.old_runs() && !exists(CONFIG) && system.calls().is_empty());
    assert_eq!(status()["migration"], Value::Null);
    nd(&["migrate", "x"]).is(2, &[]);
    nd_as(NOBODY, &["migrate"]).is(1, &["only root"]);

    // The scripts of the package were interrupted.
    write(GUARD, "", 0o644);
    let _registry = Registry::with("r1");
    nd(&["migrate"]).is(0, &["complete"]);
    system.is_complete("v2.14.0");
}

fn migrate_packages() {
    let mut system =
        System::with_packages("netdata netdata-plugin-manual netdata-plugin-xenstat netdata-user");
    // By what is there, it would be another choice.
    fs::write(home("gpu"), "").unwrap();
    let _registry = Registry::with("r1");
    let status = status();
    assert_eq!(status["migration"]["step"], "it has not begun");
    let output = nd(&["migrate"]).is(
        0,
        &[
            "Goes away: 'xenstat'",
            "Stopping the earlier Agent",
            "Starting the new Agent",
            "The migration is complete",
        ],
    );
    assert!(!output.text.contains("xenstat' in"));
    system.is_complete("v2.14.0");
    let names = components();
    assert_eq!(names, ["agent", "apps", "manual"]);
    // The guard goes between the two, and systemd reads that before the start.
    assert_eq!(
        system.calls(),
        [
            "stop netdata.service",
            "daemon-reload",
            "start netdata.service"
        ]
    );
    // A configuration that was there stays.
    assert!(!text(format!("{CONFIG}/config.yaml")).contains("Written by"));
    nd(&["migrate"]).is(0, &["no earlier installation"]);
}

fn migrate_decides_the_updates() {
    for (is_on, value) in [(true, "true"), (false, "package")] {
        reset();
        let mut system = System::with_packages("netdata netdata-plugin-apps");
        if is_on {
            system.updates_are_on();
        }
        // There is no registry in the configuration that this writes, so it cannot be done yet.
        let first = Service::of(part(&["nd-manager", "migrate"]));
        let path = format!("{CONFIG}/config.yaml");
        wait_for("the configuration", || exists(&path));
        drop(first);
        assert!(system.old_runs());
        let written = text(&path);
        assert!(
            written.contains(&format!("\nupdates: {value}\n")),
            "{written}"
        );
        assert!(!written.contains("user:"), "{written}");
        assert_eq!(fs::metadata(&path).unwrap().mode() & 0o777, 0o644);
        assert_eq!(
            status()["updates"]["follow"],
            if is_on { "channel" } else { "package" }
        );

        let registry = Registry::empty();
        registry.publish("stable", "r2");
        registry.publish("v2.14.0", "r1");
        add_configuration(&registry);
        nd(&["migrate"]).is(0, &["complete"]);
        system.is_complete(if is_on { "v2.14.1" } else { "v2.14.0" });
    }
}

fn migrate_leaves_a_service_off() {
    for (state, was_active, starts) in [
        ("disabled", false, false),
        ("disabled", true, true),
        ("masked", true, false),
        ("enabled", false, true),
    ] {
        reset();
        let mut system = System::with_packages("netdata");
        let _registry = Registry::with("r1");
        system.properties(&format!("UnitFileState={state}"));
        if !was_active {
            system.end_old();
        }
        nd(&["migrate"]).is(0, &["The migration is complete"]);
        assert!(!system.old_runs(), "{state}");
        assert_eq!(!services().is_empty(), starts, "{state} {was_active}");
        assert_eq!(active(), "v2.14.0");
        assert!(!exists(format!("{STATE}/before")) && !exists(GUARD));
    }
}

fn migrate_waits_for_a_registry() {
    let mut system = System::with_packages("netdata");
    let registry = Registry::with("r1");
    registry.judge(|_| Fate::Status(503));
    let mut command = Service::of(part(&["nd-manager", "migrate"]));
    wait_for("the first failure", || {
        status()["migration"]["error"].is_string()
    });
    std::thread::sleep(Duration::from_millis(500));
    assert!(system.old_runs() && command.is_running());
    assert!(system.calls().is_empty());
    let requests = registry.log().len();
    assert!((2..40).contains(&requests), "{requests}");
    nd(&["status"]).is(
        0,
        &[
            "Migration",
            "not complete",
            "The last attempt failed",
            "after the migration",
        ],
    );
    registry.be_good();
    assert!(command.end().success());
    system.is_complete("v2.14.0");

    // Without a rule that lets a release in, it asks later too.
    reset();
    let mut system = System::with_packages("netdata");
    let registry = Registry::with("later");
    let mut command = Service::of(part(&["nd-manager", "migrate"]));
    wait_for("the refusal", || {
        status()["migration"]["error"]
            .as_str()
            .is_some_and(|e| e.contains("v2.14.3"))
    });
    assert!(system.old_runs());
    registry.publish("stable", "r1");
    assert!(command.end().success());
    system.is_complete("v2.14.0");
}

fn migrate_twice() {
    let mut system = System::with_packages("netdata");
    let registry = Registry::with("r1");
    registry.judge(|_| Fate::Status(503));
    let mut first = Service::of(part(&["nd-manager", "migrate"]));
    wait_for("the first failure", || {
        status()["migration"]["error"].is_string()
    });
    let error = status()["migration"]["error"].clone();
    nd(&["migrate"]).is(6, &[&format!("process {}", first.0.id()), "already"]);
    // The second says nothing about the first.
    assert_eq!(status()["migration"]["error"], error);
    assert_eq!(status()["migration"]["running"], true);
    registry.be_good();
    let second = nd(&["migrate"]);
    assert!([0, 6].contains(&second.code), "{}", second.text);
    assert!(first.end().success());
    system.is_complete("v2.14.0");
}

fn migrate_beside_an_administrator() {
    // It waits for a registry, and somebody brings a copy.
    let mut system = System::with_packages("netdata netdata-plugin-manual");
    times(&[
        ("look", 100),
        ("trial", 100),
        ("first_retry", 600_000),
        ("longest_first_retry", 600_000),
    ]);
    let registry = Registry::with("r2");
    registry.judge(|_| Fate::Status(503));
    let mut command = Service::of(part(&["nd-manager", "migrate"]));
    wait_for("the first failure", || {
        status()["migration"]["error"].is_string()
    });
    let before = std::time::Instant::now();
    update("r1").is(0, &["The service does not run"]);
    assert!(command.end().success());
    assert!(before.elapsed() < Duration::from_secs(15));
    system.is_complete("v2.14.0");
    // The choice was that of the packages all the same.
    assert!(has("manual"));

    // Both begin at once.
    for _ in 0..3 {
        reset();
        let mut system = System::with_packages("netdata");
        let _registry = Registry::with("r1");
        let mut command = Service::of(part(&["nd-manager", "migrate"]));
        let output = nd(&["update"]);
        assert!([0, 5, 6].contains(&output.code), "{}", output.text);
        assert!(command.end().success());
        system.is_complete("v2.14.0");
    }
}

fn migrate_to_an_agent_that_fails() {
    let mut system = System::with_packages("netdata netdata-plugin-apps");
    let registry = Registry::with("dies");
    let back = match has_apt() {
        true => "apt-get install --allow-downgrades netdata=2.13.1 netdata-plugin-apps=2.13.1",
        false => "dnf downgrade netdata-2.13.1",
    };
    let line = format!("To return to the earlier installation: {back}");
    nd(&["migrate"]).is(5, &["the new Agent fails", &line]);
    assert!(exists(format!("{STATE}/before")));
    let output = nd(&["status"]).is(0, &["not complete", "The way back", back]);
    assert!(!output.text.contains("after the migration"));
    // Again, as systemd does it.
    nd(&["migrate"]).is(5, &["the new Agent fails"]);
    assert_eq!(
        system
            .calls()
            .iter()
            .filter(|c| c.starts_with("stop"))
            .count(),
        1
    );

    registry.publish("stable", "r3");
    nd(&["update"]).is(0, &[]);
    systemctl(&["start", "netdata.service"]);
    nd(&["migrate"]).is(0, &["The new Agent answers", "complete"]);
    system.is_complete("v2.14.2");
}

/// Nobody does anything here but systemd, which starts again what failed.
fn migrate_then_a_fix() {
    let mut system = System::with_packages("netdata netdata-plugin-apps");
    let registry = Registry::with("dies");
    eager();
    nd(&["migrate"]).is(5, &["the new Agent fails"]);
    registry.publish("stable", "r4");
    let mut is_fixed = works("v2.14.4");
    let start = std::time::Instant::now();
    while !is_fixed() {
        assert!(
            start.elapsed() < Duration::from_secs(30),
            "{}",
            nd(&["status"]).text
        );
        assert!(exists(format!("{STATE}/before")));
        if services().is_empty() {
            systemctl(&["start", "netdata.service"]);
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    // Also the next looks do not wait for the end of the migration.
    let looks = || record("checks.json")["number"].as_u64().unwrap();
    let before = looks();
    wait_for("another look", || looks() > before);
    assert!(exists(format!("{STATE}/before")));
    nd(&["migrate"]).is(0, &["The new Agent answers", "complete"]);
    system.is_complete("v2.14.4");
    assert!(has("apps"));
    drop(system);

    // Without it, the migration and the update are both children of the service, one after the other.
    reset();
    let mut system = System::new();
    system.packages("netdata netdata-plugin-manual");
    let registry = Registry::with("dies");
    eager();
    let (service, _) = supervise(Service::start(), "the failure", || {
        service_log().contains("the new Agent fails")
    });
    assert!(exists(format!("{STATE}/before")));
    registry.publish("stable", "r4");
    let (service, _) = supervise(service, "the fix", works_with_migration());
    system.is_complete("v2.14.4");
    assert!(has("manual"));
    service.stop();
}

fn works_with_migration() -> impl FnMut() -> bool {
    let mut is_fixed = works("v2.14.4");
    move || is_fixed() && !exists(format!("{STATE}/before"))
}

fn migrate_without_systemd() {
    let mut system = System::new();
    system.packages("netdata netdata-plugin-manual");
    let _registry = Registry::with("r1");
    // It starts the migration itself.
    let service = Service::start();
    wait_for("the end of the migration", || {
        !exists(format!("{STATE}/before"))
    });
    system.is_complete("v2.14.0");
    assert!(has("manual"));
    assert!(service_log().contains("The migration is complete"));
    service.stop();

    // By hand, before the service starts. Updates may be off: this is no update.
    reset();
    let mut system = System::new();
    system.packages("netdata");
    let registry = Registry::with("r1");
    registry.configure("updates: false");
    nd(&["migrate"]).is(0, &["Start the service"]);
    assert_eq!(active(), "v2.14.0");
    assert!(exists(format!("{STATE}/before")));
    let service = Service::start();
    wait_for("the end of the migration", || {
        !exists(format!("{STATE}/before"))
    });
    system.is_complete("v2.14.0");
    service.stop();
}

/// The service starts with the system and waits.
fn migrate_after_a_restart() {
    let mut system = System::with_packages("netdata");
    system.restart();
    let registry = Registry::with("r1");
    assert!(systemctl(&["start", "netdata.service"]));
    wait_for("the service", || status()["service"].is_object());
    nd(&["status"]).is(0, &["waits for the migration", "not complete"]);
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(
        registry.log().len(),
        0,
        "the service must leave it to the migration"
    );
    system.calls();
    nd(&["migrate"]).is(0, &["complete"]);
    system.is_complete("v2.14.0");
    // It was nd-manager already.
    assert_eq!(system.calls(), ["daemon-reload"]);
}

fn migrate_keeps_the_user() {
    let config = || text(format!("{CONFIG}/config.yaml"));
    // Everything ends before the first change.
    let ends = |system: &mut System, code: i32, texts: &[&str]| {
        nd(&["migrate"]).is(code, texts);
        assert!(
            system.old_runs()
                && !exists(format!("{CONFIG}/config.yaml"))
                && system.calls().is_empty()
        );
    };
    let conf = "/etc/netdata/netdata.conf";

    let mut system = System::with_packages("netdata");
    write(conf, "[global]\nrun as user = root\n", 0o644);
    ends(&mut system, 3, &["privileges of root"]);
    write(conf, "[global]\nrun as user = nobody-here\n", 0o644);
    ends(&mut system, 1, &["'nobody-here' does not exist"]);
    system.properties("User=another");
    ends(&mut system, 1, &["'another' does not exist"]);
    system.properties("User=root");
    // Its owner could become any user of the system.
    write(conf, "[global]\nrun as user = netdata-fetch\n", 0o644);
    chown(conf, Some(NETDATA), Some(NETDATA)).unwrap();
    ends(
        &mut system,
        3,
        &["users other than root can change that file"],
    );
    fs::remove_file(conf).unwrap();
    symlink("/opt/t/unit/conf", conf).unwrap();
    write(
        "/opt/t/unit/conf",
        "[global]\nrun as user = nobody-here\n",
        0o644,
    );
    ends(&mut system, 1, &["'nobody-here' does not exist"]);
    fs::remove_file(conf).unwrap();

    write(conf, "[global]\nrun as user = daemon\n", 0o644);
    let first = Service::of(part(&["nd-manager", "migrate"]));
    wait_for("the configuration", || {
        exists(format!("{CONFIG}/config.yaml"))
    });
    drop(first);
    assert!(
        config().contains("user: \"daemon\"\n")
            && config().contains("'run as user' in /etc/netdata"),
        "{}",
        config()
    );
    let registry = Registry::empty();
    registry.publish("v2.14.0", "r1");
    add_configuration(&registry);
    let (uid, gid) = daemon();
    chown(home("agent"), Some(uid), Some(gid)).unwrap();
    nd(&["migrate"]).is(0, &["complete"]);
    system.is_complete("v2.14.0");
    let pid = text(home("agent/pid"));
    assert_eq!(
        fs::metadata(format!("/proc/{}", pid.trim())).unwrap().uid(),
        uid
    );
}

/// The earlier Agent read them as root, and the new one never is.
fn migrate_settings_of_root() {
    let private = |file: &str, group: u32| {
        write(file, "[global]\nx = y\n", 0o600);
        chown(file, Some(0), Some(group)).unwrap();
    };
    let is_readable = |file: &str| {
        let meta = fs::metadata(file).unwrap();
        assert_eq!(
            (meta.gid(), meta.mode() & 0o777),
            (NETDATA, 0o640),
            "{file}"
        );
    };
    // Another group would lose its access.
    let refused = [
        "nothing was stopped",
        "cannot read",
        "with the number 9 has access",
    ];
    for name in ["netdata.conf", "stream.conf"] {
        let file = format!("/etc/netdata/{name}");
        let mut system = System::with_packages("netdata");
        let _registry = Registry::with("r1");
        private(&file, 9);
        fs::set_permissions(&file, Permissions::from_mode(0o640)).unwrap();
        nd(&["migrate"]).is(3, &refused);
        assert!(system.old_runs() && system.calls().is_empty());
        assert!(!exists(format!("{STATE}/store/current")));
        private(&file, 0);
        nd(&["migrate"]).is(0, &["could not read", "complete"]);
        system.is_complete("v2.14.0");
        is_readable(&file);
        reset();

        let there = format!("{STATIC}/etc/netdata/{name}");
        let mut system = System::with_static();
        let _registry = Registry::with("r1");
        private(&there, 9);
        fs::set_permissions(&there, Permissions::from_mode(0o640)).unwrap();
        nd(&["migrate"]).is(3, &refused);
        assert_eq!((static_agents().len(), services().len()), (1, 0));
        assert!(system.calls().is_empty());
        private(&there, 0);
        nd(&["migrate"]).is(0, &["could not read", "complete"]);
        system.is_complete("v2.14.0");
        is_readable(&file);
        reset();
    }
}

fn migrate_corrects_the_unit() {
    let mut system = System::with_packages("netdata");
    let _registry = Registry::with("r1");
    // As the drop-in of an administrator. The one of the migration has to come later.
    write(
        format!("{DROP_INS}/zzz.conf"),
        "[Service]\nUser=netdata\n",
        0o644,
    );
    system.properties(&format!("DropInPaths={DROP_INS}/zzz.conf\nUser=netdata"));
    nd(&["migrate"]).is(0, &["Wrote 'User=root'", "Was 'netdata'"]);
    system.is_complete("v2.14.0");
    let written = text(format!("{DROP_INS}/zzzz-nd-manager.conf"));
    assert!(
        written.contains("[Service]\n") && written.contains("\nUser=root\n"),
        "{written}"
    );
    assert!(!written.contains("Capability"), "{written}");
    assert_eq!(
        text(format!("{DROP_INS}/zzz.conf")),
        "[Service]\nUser=netdata\n"
    );

    // systemd does not do what the file says.
    reset();
    let mut system = System::with_packages("netdata");
    let _registry = Registry::with("r1");
    write(SYSTEMCTL, SYSTEMD.replace("$unit/loaded 2", "2"), 0o755);
    system.properties("Type=forking");
    nd(&["migrate"]).is(1, &["does not change"]);
    assert!(system.old_runs());
}

fn migrate_corrects_netdata_conf() {
    let mut system = System::with_packages("netdata");
    let _registry = Registry::with("r1");
    let conf = "/etc/netdata/netdata.conf";
    let old = "[directories]\n\tweb = /usr/share/netdata/web\n\tcache = /srv/cache\n\tstock data = /usr/share/netdata/mine\n";
    write(conf, old, 0o640);
    chown(conf, Some(0), Some(NETDATA)).unwrap();
    write(
        "/etc/netdata/health.d/x.conf",
        "exec: /usr/libexec/netdata/plugins.d/alarm-notify.sh\n",
        0o644,
    );
    write("/etc/netdata/fine.conf", "# /opt/netdata/x\n", 0o644);
    nd(&["migrate"]).is(
        0,
        &[
            "Made a comment of '[directories] web'",
            "Look at '[directories] stock data'",
            "Look at /etc/netdata/health.d/x.conf:1",
        ],
    );
    system.is_complete("v2.14.0");
    let new = text(conf);
    assert!(
        new.contains("\n#\tweb = /usr/share/netdata/web\n\tcache = /srv/cache\n"),
        "{new}"
    );
    let copy = format!("{conf}.before-nd-manager");
    assert_eq!(text(&copy), old);
    for path in [conf, &copy] {
        let meta = fs::metadata(path).unwrap();
        assert_eq!(
            (meta.mode() & 0o777, meta.uid(), meta.gid()),
            (0o640, 0, NETDATA),
            "{path}"
        );
    }

    // A file that somebody manages in another place.
    reset();
    let mut system = System::with_packages("netdata");
    let _registry = Registry::with("r1");
    write("/opt/t/unit/conf", old, 0o644);
    symlink("/opt/t/unit/conf", conf).unwrap();
    nd(&["migrate"]).is(
        0,
        &[
            "Remove '[directories] web' from /etc/netdata/netdata.conf",
            "is a link",
        ],
    );
    system.is_complete("v2.14.0");
    assert_eq!(text("/opt/t/unit/conf"), old);
}

/// Whatever stands there, the system gets its Agent.
fn migrate_with_a_strange_list() {
    let before = format!("{STATE}/before");
    let fifo = || {
        let path = CString::new(before.clone()).unwrap();
        // SAFETY: the path is a valid string.
        assert_eq!(unsafe { libc::mkfifo(path.as_ptr(), 0o644) }, 0);
    };
    let cases: [(&str, &dyn Fn()); 6] = [
        ("empty", &|| fs::write(&before, "").unwrap()),
        ("noise", &|| {
            fs::write(&before, [0, 255, 10, 32, 10, 27, 91, 10, 200]).unwrap()
        }),
        ("commands", &|| {
            fs::write(
                &before,
                "netdata 1; reboot\nstatic /etc\nstatic /opt/netdata/../..\n",
            )
            .unwrap()
        }),
        ("large", &|| {
            fs::write(&before, vec![b'x'; 2 << 20]).unwrap()
        }),
        ("link", &|| symlink("/etc/passwd", &before).unwrap()),
        ("pipe", &fifo),
    ];
    for (name, make) in cases {
        reset();
        let mut system = System::with_systemd();
        write(GUARD, "", 0o644);
        let _registry = Registry::with("r1");
        make();
        let texts: &[&str] = if name == "empty" {
            &[]
        } else {
            &["is damaged"]
        };
        let output = nd(&["migrate"]).is(0, texts);
        assert!(!output.text.contains(['\u{1b}', '\0']), "{name}");
        system.is_complete("v2.14.0");
        // By what is there.
        assert!(has("apps"), "{name}");
    }
}

#[track_caller]
pub fn state_is_here() {
    assert_eq!(text(format!("/{ID_FILE}")), ID);
    let is = |path: &str, mode: u32, uid: u32| {
        let meta = fs::symlink_metadata(path).unwrap();
        assert_eq!((meta.mode() & 0o7777, meta.uid()), (mode, uid), "{path}");
    };
    is("/var/lib/netdata", 0o770, NETDATA);
    is("/var/cache/netdata", 0o755, NETDATA);
    is("/var/log/netdata", 0o755, NETDATA);
    is("/etc/netdata", 0o755, 0);
    is("/var/lib/netdata/cloud.d/token", 0o600, NETDATA);
    is("/etc/netdata/health.d/mine.conf", 0o640, 0);
    assert_eq!(
        fs::read("/var/cache/netdata/dbengine/metrics").unwrap(),
        vec![7; 100_000]
    );
    assert_eq!(text("/etc/netdata/edit-config"), "new");
    assert!(!exists("/etc/netdata/orig"));
    assert!(text("/etc/netdata/netdata.conf").contains("\n# lib = /opt/netdata/var/lib/netdata\n"));
    // The way back.
    assert_eq!(text(format!("{STATIC}/{ID_FILE}")), ID);
    for dir in [
        "/etc/netdata",
        "/var/lib/netdata",
        "/var/cache/netdata",
        "/var/log/netdata",
    ] {
        assert!(!exists(format!("{dir}/.nd-manager-migrate.new")), "{dir}");
    }
}

fn migrate_a_static_agent() {
    let mut system = System::with_static();
    system.updates_are_on();
    let _registry = Registry::with("r1");
    nd(&["migrate"]).is(
        0,
        &[
            "Copied /opt/netdata/var/lib/netdata to /var/lib/netdata",
            "To delete it: rm -rf /opt/netdata",
            "complete",
        ],
    );
    system.is_complete("v2.14.0");
    state_is_here();
    assert_eq!(
        system.calls(),
        [
            "stop netdata.service",
            "daemon-reload",
            "daemon-reload",
            "start netdata.service"
        ]
    );
    // The job of the static installation would install that again.
    assert!(text(format!("{UNIT}/updater")).contains("--enable-auto-updates interval\n"));

    // After a restart of the system, the earlier Agent goes on.
    reset();
    let mut system = System::with_static();
    let _registry = Registry::with("r1");
    system.restart();
    update("r1").is(0, &[]);
    systemctl(&["start", "netdata.service"]);
    assert_eq!((static_agents().len(), services().len()), (1, 0));
    nd(&["status"]).is(
        0,
        &["from the static installation in /opt/netdata, not complete"],
    );
    nd(&["migrate"]).is(0, &["complete"]);
    system.is_complete("v2.14.0");
    state_is_here();
}

/// Nobody stopped it, so it could still write.
fn migrate_a_static_agent_that_stays() {
    let mut system = System::with_static();
    let _registry = Registry::with("r1");
    // systemd knows nothing of it.
    fs::remove_file(format!("{UNIT}/pid")).unwrap();
    assert!(system.old_runs());
    nd(&["migrate"]).is(
        0,
        &["Stopping the Agent of the static installation", "complete"],
    );
    system.is_complete("v2.14.0");
    state_is_here();
}

/// The directories of the state are on the disk that the tests can fill.
pub fn link_state_to_small_disk() {
    let disk = Path::new(STATE).join("disk");
    fs::create_dir_all(&disk).unwrap();
    fs::remove_dir_all("/var/lib/netdata").unwrap();
    fs::remove_dir_all("/var/cache/netdata").unwrap();
    for name in ["lib", "cache"] {
        fs::create_dir(disk.join(name)).unwrap();
        symlink(disk.join(name), format!("/var/{name}/netdata")).unwrap();
    }
}

fn migrate_needs_room() {
    let mut system = System::with_static();
    let _registry = Registry::with("r1");
    link_state_to_small_disk();
    write(
        format!("{STATIC}/var/cache/netdata/large"),
        vec![1; 60 << 20],
        0o644,
    );
    fill_disk_until(80 << 20);
    nd(&["migrate"]).is(1, &["needs", "MiB", "80 MiB are free", "make room"]);
    // Nothing has begun.
    assert!(
        system.old_runs()
            && !exists(format!("{CONFIG}/config.yaml.new"))
            && system.calls().is_empty()
    );
    assert_eq!(text(format!("{STATE}/before")), "static /opt/netdata\n");
    assert_eq!(active(), "");
    // Enough for the copy, but not for a release too.
    fs::remove_file(format!("{STATE}/fill")).unwrap();
    fill_disk_until(94 << 20);
    let output = nd(&["migrate"]);
    assert!(output.code == 1 && system.old_runs(), "{}", output.text);
    assert_eq!(active(), "", "{}", output.text);
    fs::remove_file(format!("{STATE}/fill")).unwrap();
    nd(&["migrate"]).is(0, &["complete"]);
    system.is_complete("v2.14.0");
}

/// Somebody else needs the room while the state is copied.
fn migrate_fills_the_disk() {
    let mut system = System::with_static();
    let _registry = Registry::with("r1");
    link_state_to_small_disk();
    write(
        format!("{STATIC}/var/lib/netdata/large"),
        vec![1; 100 << 20],
        0o644,
    );
    // So nothing is copied before.
    change_times(&[("rest", 3_600_000)]);
    // At the time of the stop, the room was looked at for the last time.
    let greedy = SYSTEMD.replace(
        "    kill $pid\n",
        "    kill $pid\n    head -c 110M /dev/zero > /var/lib/netdata-manager/fill\n",
    );
    write(SYSTEMCTL, greedy, 0o755);
    nd(&["migrate"]).is(
        1,
        &[
            "cannot copy",
            "No space left",
            "The earlier Agent runs again",
        ],
    );
    assert!(text(format!("{STATE}/before")).contains("copying /opt/netdata"));
    assert_eq!((static_agents().len(), text(KEPT)), (1, KEPT_UNIT.into()));
    // What was copied is gone, so others can work.
    assert_eq!(fs::read_dir("/var/lib/netdata/").unwrap().count(), 0);
    nd(&["status"]).is(0, &["not complete", "No space left"]);
    assert_eq!(count("start"), 0);
    write(SYSTEMCTL, SYSTEMD, 0o755);
    fs::remove_file(format!("{STATE}/fill")).unwrap();
    nd(&["migrate"]).is(0, &["complete"]);
    system.is_complete("v2.14.0");
}

/// An installation of long ago left something.
fn migrate_makes_room_for_the_state() {
    let mut system = System::with_static();
    let _registry = Registry::with("r1");
    write("/var/lib/netdata/registry/other", "theirs", 0o644);
    write("/etc/netdata/health.d/old.conf", "theirs", 0o644);
    nd(&["migrate"]).is(
        0,
        &[
            "Renamed /var/lib/netdata to 'netdata.before-migration'",
            "Renamed /etc/netdata/health.d to 'health.d.before-migration'",
        ],
    );
    system.is_complete("v2.14.0");
    state_is_here();
    assert_eq!(
        text("/var/lib/netdata.before-migration/registry/other"),
        "theirs"
    );
    assert_eq!(
        text("/etc/netdata/health.d.before-migration/old.conf"),
        "theirs"
    );
    assert!(!exists("/var/lib/netdata/registry/other"));
    assert!(!exists("/var/cache/netdata.before-migration"));

    // On a disk of its own, or a link to one, that is for the administrator.
    reset();
    let mut system = System::with_static();
    let _registry = Registry::with("r1");
    link_state_to_small_disk();
    write("/var/lib/netdata/file", "theirs", 0o644);
    nd(&["migrate"]).is(3, &["/var/lib/netdata has files of another installation"]);
    fs::remove_file("/var/lib/netdata/file").unwrap();
    nd(&["migrate"]).is(0, &["complete"]);
    system.is_complete("v2.14.0");

    // One in the other would never end.
    reset();
    let system = System::with_static();
    let _registry = Registry::with("r1");
    fs::remove_dir("/var/cache/netdata").unwrap();
    symlink(
        "/opt/netdata/var/cache/netdata/dbengine",
        "/var/cache/netdata",
    )
    .unwrap();
    nd(&["migrate"]).is(3, &["one is in the other"]);
    drop(system);
}

/// What is outside, and must stay as it is.
fn outside() -> Vec<(String, u32, u32, String)> {
    ["secret", "dir", "dir/file"]
        .iter()
        .map(|name| {
            let path = format!("/opt/outside/{name}");
            let meta = fs::symlink_metadata(&path).unwrap();
            (
                path.clone(),
                meta.mode(),
                meta.uid(),
                fs::read_to_string(&path).unwrap_or_default(),
            )
        })
        .collect()
}

fn make_outside() {
    write("/opt/outside/secret", SECRET, 0o600);
    write("/opt/outside/dir/file", SECRET, 0o600);
}

/// Every file with the secret has the owner and the mode of before.
fn is_secret_safe(dir: &str) {
    for entry in fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        let meta = fs::symlink_metadata(&path).unwrap();
        if meta.is_dir() {
            is_secret_safe(path.to_str().unwrap());
        } else if meta.is_file()
            && fs::read_to_string(&path).is_ok_and(|text| text.contains(SECRET))
        {
            let is_theirs = path.ends_with("cloud.d/token");
            assert!(
                is_theirs || (meta.uid(), meta.mode() & 0o7777) == (0, 0o600),
                "{}",
                path.display()
            );
        }
    }
}

fn migrate_hostile_state() {
    let mut system = System::with_static();
    let _registry = Registry::with("r1");
    make_outside();
    let before = outside();
    let there = |name: &str| format!("{STATIC}/var/lib/netdata/{name}");
    symlink("/opt/outside/secret", there("link")).unwrap();
    symlink("/opt/outside/dir", there("links")).unwrap();
    symlink("../../../../../../../opt/outside/secret", there("relative")).unwrap();
    fs::hard_link("/opt/outside/secret", there("hard")).unwrap();
    write(there("setuid"), "x", 0o6755);
    write(there("a\nCopied everything \u{1b}[2J"), "x", 0o644);
    fs::create_dir(there("-rf")).unwrap();
    let name = [there("bytes ").into_bytes(), vec![0xff, 0xfe]].concat();
    use std::os::unix::ffi::OsStrExt;
    fs::write(std::ffi::OsStr::from_bytes(&name), "x").unwrap();
    for (name, kind) in [("pipe", libc::S_IFIFO), ("etc", libc::S_IFIFO)] {
        let path = CString::new(there(name)).unwrap();
        // SAFETY: the path is a valid string.
        assert_eq!(unsafe { libc::mknod(path.as_ptr(), kind | 0o666, 0) }, 0);
    }
    let _socket = std::os::unix::net::UnixListener::bind(there("socket")).unwrap();
    // Where the copy goes, that user was before.
    symlink("/opt/outside/dir", "/var/lib/netdata/registry").unwrap();
    lchown("/var/lib/netdata/registry", Some(NETDATA), Some(NETDATA)).unwrap();
    chown("/var/lib/netdata", Some(NETDATA), Some(NETDATA)).unwrap();
    write(format!("{STATE}/before"), "copying /opt/netdata\n", 0o644);

    let output = nd(&["migrate"]).is(0, &["hard: it belongs to root", "complete"]);
    assert!(!output.text.contains('\u{1b}'), "{}", output.text);
    system.is_complete("v2.14.0");
    state_is_here();
    assert_eq!(outside(), before);
    is_secret_safe("/var/lib/netdata");
    let here = |name: &str| fs::symlink_metadata(format!("/var/lib/netdata/{name}"));
    for name in ["link", "links", "relative"] {
        assert!(here(name).unwrap().is_symlink(), "{name}");
    }
    // Its content would be a secret that the Agent gets.
    assert!(here("hard").is_err());
    assert_eq!(here("setuid").unwrap().mode() & 0o7777, 0o755);
    assert!(here("pipe").is_err() && here("etc").is_err() && here("socket").is_err());
    assert!(here("-rf").unwrap().is_dir());
}

/// Few, so that each changes often.
const NAMES: usize = 4;

fn exchange(one: &str, other: &str) {
    let [one, other] = [one, other].map(|path| CString::new(path).unwrap());
    // SAFETY: both are valid strings. That it fails is fine.
    unsafe {
        libc::syscall(
            libc::SYS_renameat2,
            libc::AT_FDCWD,
            one.as_ptr(),
            libc::AT_FDCWD,
            other.as_ptr(),
            libc::RENAME_EXCHANGE,
        )
    };
}

/// The user of the Agent puts links in the place of files and directories all the time, on both sides.
fn migrate_state_that_changes() {
    let end = std::time::Instant::now() + Duration::from_secs(if stride() > 1 { 6 } else { 25 });
    let mut rounds = 0;
    while std::time::Instant::now() < end {
        reset();
        let system = System::with_static();
        let _registry = Registry::with("r1");
        make_outside();
        let before = outside();
        // A copy that was killed when the user had the directory already.
        write(format!("{STATE}/before"), "copying /opt/netdata\n", 0o644);
        let roots = [
            format!("{STATIC}/var/lib/netdata"),
            "/var/lib/netdata".into(),
        ];
        for root in &roots {
            for n in 0..NAMES {
                write(format!("{root}/sub/{n}/file"), "x", 0o644);
                symlink("/opt/outside/secret", format!("{root}/sub/{n}/link")).unwrap();
                symlink("/opt/outside/dir", format!("{root}/sub/{n}.link")).unwrap();
            }
            own(root);
        }
        let done = AtomicBool::new(false);
        std::thread::scope(|scope| {
            for root in &roots {
                let done = &done;
                scope.spawn(move || {
                    // SAFETY: the raw call changes the user of this thread only.
                    let changed =
                        unsafe { libc::syscall(libc::SYS_setresuid, NETDATA, NETDATA, NETDATA) };
                    assert_eq!(changed, 0);
                    while !done.load(Ordering::Relaxed) {
                        for n in 0..NAMES {
                            exchange(&format!("{root}/sub/{n}"), &format!("{root}/sub/{n}.link"));
                            let below = format!("{root}/sub/{n}");
                            exchange(&format!("{below}/file"), &format!("{below}/link"));
                        }
                    }
                });
            }
            // It may give up, but not do something wrong.
            for _ in 0..3 {
                let output = nd(&["migrate"]);
                assert!([0, 1].contains(&output.code), "{}", output.text);
                if output.code == 0 {
                    break;
                }
            }
            done.store(true, Ordering::Relaxed);
        });
        assert_eq!(outside(), before);
        is_secret_safe("/var/lib/netdata");
        rounds += 1;
        drop(system);
    }
    println!("  {rounds} rounds");
}

/// Something still uses the earlier installation, and gives it another identity as soon as the first was copied.
fn migrate_another_identity() {
    let mut system = System::with_static();
    let _registry = Registry::with("r1");
    let large = format!("{STATIC}/var/cache/netdata/large");
    write(large, vec![1; 50 << 20], 0o644);
    change_times(&[("rest", 3_600_000)]);
    let old = format!("{STATIC}/{ID_FILE}");
    let done = AtomicBool::new(false);
    std::thread::scope(|scope| {
        scope.spawn(|| {
            while !done.load(Ordering::Relaxed) && !exists(format!("/{ID_FILE}")) {
                std::hint::spin_loop();
            }
            write(&old, "another", 0o644);
        });
        let output = nd(&["migrate"]);
        done.store(true, Ordering::Relaxed);
        output.is(1, &["the identity in", "is not that of"]);
    });
    assert_eq!(count("start"), 0);
    nd(&["migrate"]).is(0, &["complete"]);
    assert_eq!(text(format!("/{ID_FILE}")), "another");
    write(&old, ID, 0o644);
    write(format!("/{ID_FILE}"), ID, 0o644);
    system.is_complete("v2.14.0");
}

/// Kills the migration at each step, and then goes on, half of the times after a restart of the system.
fn dies_anywhere(new: impl Fn() -> System, check: impl Fn()) {
    let mut last = String::new();
    // One for all, because its thread does not end.
    let registry = Registry::with("r1");
    for number in (1..).step_by(stride()) {
        reset();
        let mut system = new();
        registry.configure("");
        let output = finish(traced(number, &["migrate"]));
        if output.code != KILLED {
            output.is(0, &["complete"]);
            system.is_complete("v2.14.0");
            assert!(number > 100, "{number}");
            println!("  {number} steps, the last was {last}");
            let steps = text(LOG);
            let after = steps.split_once("unlink /var/lib/netdata-manager/before\n");
            let after = after.expect("it is deleted").1;
            assert_eq!(
                after.trim(),
                "sync \nunlink /run/netdata-manager/migration.json\nunlink /var/lib/netdata-manager/unused-copy"
            );
            return;
        }
        last = text(LOG).lines().last().unwrap().to_owned();
        let step = format!("step {number}, {last}");
        // Always one of the two, or nobody because of the change.
        assert!(static_agents().is_empty() || count("start") == 0, "{step}");
        if number / stride() % 2 == 1 {
            system.restart();
            assert!(systemctl(&["start", "netdata.service"]));
        }
        let is_over = !exists(format!("{STATE}/before")) && !exists(GUARD);
        let output = nd(&["migrate"]);
        assert_eq!(output.code, 0, "{step}: {}", output.text);
        assert_eq!(
            output.text.contains("no earlier installation"),
            is_over,
            "{step}: {}",
            output.text
        );
        runs("v2.14.0");
        assert!(
            !system.old_runs() && !exists(format!("{STATE}/before")) && !exists(GUARD),
            "{step}"
        );
        assert_eq!(count("overlap"), 0, "{step}");
        assert_eq!(status()["problems"], serde_json::json!([]), "{step}");
        check();
    }
}

fn migrate_dies_anywhere() {
    let new = || {
        let system = System::with_packages("netdata netdata-plugin-manual");
        system.properties("User=netdata");
        write(
            "/etc/netdata/netdata.conf",
            "[directories]\nweb = /usr/share/netdata/web\n",
            0o644,
        );
        system
    };
    dies_anywhere(new, || {
        assert!(has("manual"));
        assert!(text("/etc/netdata/netdata.conf").contains("\n#web ="));
        let copy = text("/etc/netdata/netdata.conf.before-nd-manager");
        assert_eq!(copy, "[directories]\nweb = /usr/share/netdata/web\n");
        assert!(text(format!("{DROP_INS}/zz-nd-manager.conf")).contains("User=root"));
        assert_eq!(text(format!("/{ID_FILE}")), ID);
    });
}

fn migrate_a_static_agent_dies_anywhere() {
    let new = || {
        let system = System::with_static();
        write("/var/lib/netdata/registry/other", "theirs", 0o644);
        system
    };
    dies_anywhere(new, || {
        state_is_here();
        assert_eq!(
            text("/var/lib/netdata.before-migration/registry/other"),
            "theirs"
        );
        assert!(!exists("/var/lib/netdata.before-migration.1"));
    });
}

fn updates_follow_the_package() {
    times(&[
        ("look", 2000),
        ("trial", 100),
        ("first_retry", 100),
        ("longest_first_retry", 500),
    ]);
    let registry = Registry::empty();
    registry.publish("stable", "r3");
    registry.publish("v2.14.0", "r1");
    // The channel is that of the package too.
    registry.configure("updates: package\nchannel: nightly");
    let service = Service::with("v2.14.0");
    settled();
    nd(&["check"]).is(0, &["v2.14.0 is active, and there is no newer release"]);
    nd(&["update"]).is(0, &["already active"]);
    nd(&["status"]).is(0, &["Only to the release with the version of the package"]);
    service.stop();

    // A new package: nobody waits for the next day, also if the service did not look again since the last release.
    let schedule = text(format!("{STATE}/schedule.json"));
    assert!(schedule.contains("\"newer\""), "{schedule}");
    fs::write(home("version"), "v2.14.1").unwrap();
    registry.publish("v2.14.1", "r3");
    let service = Service::with("v2.14.0");
    wait_for("a look", || status()["check"]["error"].is_string());
    nd(&["update"]).is(1, &["it has release v2.14.2 under the name of this one"]);
    assert_eq!(active(), "v2.14.0");
    registry.publish("v2.14.1", "r2");
    nd(&["update"]).is(0, &[]);
    runs("v2.14.1");
    service.stop();
    fs::write(home("version"), "v2.14.2").unwrap();
    registry.publish("v2.14.2", "r3");
    let service = Service::with("v2.14.1");
    runs("v2.14.2");
    settled();
    service.stop();

    // Back to an earlier package: the release stays until somebody returns.
    fs::write(home("version"), "v2.14.1").unwrap();
    nd(&["update"]).is(0, &["v2.14.2 is active, which is newer than the package"]);
    assert_eq!(active(), "v2.14.2");

    // The package of a new major version is the consent to its release, but not to one that comes in another way.
    nd(&["update", "--from", &layout("major")]).is(3, &["new major version", "--accept-major"]);
    fs::write(home("version"), "v3.0.0").unwrap();
    registry.publish("v3.0.0", "major");
    let service = Service::with("v2.14.2");
    runs("v3.0.0");
    service.stop();
}
