// SPDX-License-Identifier: GPL-3.0-or-later

use std::{io, sync::Mutex, time::Instant};

use user_names::Names;

use super::*;
use crate::files::FileKind;
use crate::{
    scan::Scanner,
    system::{System as _, Title, fake::Fake},
};

struct Rig {
    system: Fake,
    scanner: Scanner,
    app_groups: AppGroups,
    families: Families,
    names: TargetNames,
    now: u64,
}

impl Rig {
    fn new(config: &str, targets: usize) -> Self {
        Self::on(Fake::KNOWN, config, targets)
    }

    fn on(known: Known, config: &str, targets: usize) -> Self {
        // not all systems have these from the start
        let managers = "managers: systemd containerd-shim-runc-v2 tini\n";
        let app_groups = AppGroups::parse(&format!("{managers}{config}"));
        let limits = Limits {
            targets,
            retire_after: 2,
        };
        let mut system = Fake::default();
        system.start(1, 0, "systemd");
        Self {
            system,
            scanner: Scanner::new(Some(OpenFiles::new(0, 1))),
            families: Families::new(&app_groups, limits, known, &Settings::DEFAULT),
            app_groups,
            names: TargetNames::new(std::path::Path::new("")),
            now: 0,
        }
    }

    fn scan(&mut self) {
        self.now += 1;
        self.scanner
            .scan(&mut self.system, &self.app_groups)
            .unwrap();
        let Scanner { table, files, .. } = &mut self.scanner;
        self.families
            .update(table, files, &self.app_groups, &mut self.names, self.now);
        self.families.retire(self.now);
    }

    fn app(&self, id: u32) -> &Target {
        let app = self.scanner.table.get(id).unwrap().member.app.unwrap();
        self.families.apps.targets.get(app).unwrap()
    }

    fn name(&self, id: u32) -> &str {
        &self.app(id).name
    }

    fn user(&self, id: u32) -> &str {
        let user = self.scanner.table.get(id).unwrap().member.user.unwrap();
        &self.families.users.targets.get(user).unwrap().name
    }
}

#[test]
fn helpers_are_counted_with_what_started_them() {
    let mut rig = Rig::new("sql: mysqld*\n", 100);
    rig.system.start(10, 1, "server");
    rig.system.start(11, 10, "helper");
    rig.system.start(12, 11, "mysqld");
    rig.system.start(13, 12, "mysql-helper");
    // a container
    rig.system.start(20, 1, "containerd-shim-runc-v2");
    rig.system.start(21, 20, "web");
    rig.system.start(22, 21, "worker");
    rig.scan();
    assert_eq!(rig.name(1), "systemd");
    for id in [10, 11] {
        assert_eq!(rig.name(id), "server");
    }
    for id in [12, 13] {
        assert_eq!(rig.name(id), "sql");
    }
    assert_eq!(rig.name(20), "containerd-shim-runc-v2");
    assert_eq!((rig.name(21), rig.name(22)), ("web", "web"));
    assert_eq!(rig.app(10).usage.processes, 2);
}

#[test]
fn a_process_belongs_to_the_service_that_started_it() {
    let mut rig = Rig::on(
        Known::WINDOWS,
        "managers: services netdata\nsite: *queuing*",
        100,
    );
    let title = |text: &str, is_service| {
        Some(Title {
            text: text.into(),
            is_service,
        })
    };
    rig.system.start(10, 1, "services");
    rig.system.start(20, 10, "svchost").title = title("Print Spooler", true);
    rig.system.start(21, 20, "helper").title = title("Print Helper", false);
    rig.system.start(30, 10, "netdata").title = title("Netdata Agent", true);
    rig.system.start(31, 30, "plugin");
    rig.system.start(40, 10, "mqsvc").title = title("Message Queuing", true);
    rig.scan();
    let service = |rig: &Rig, id| {
        let id = rig.scanner.table.get(id).unwrap().member.service.unwrap();
        rig.families
            .services
            .targets
            .get(id)
            .unwrap()
            .name
            .to_string()
    };
    for id in [20, 21] {
        assert_eq!(service(&rig, id), "Print Spooler");
    }
    assert_eq!(service(&rig, 30), "Netdata Agent");
    for id in [1, 10, 31] {
        assert_eq!(service(&rig, id), "not-services");
    }
    // groups of the configuration and targets know titles too
    assert_eq!((rig.name(40), rig.name(21)), ("site", "Print Spooler"));
    assert_eq!(rig.name(31), "plugin");

    // another service starts where there was none, and one ends
    rig.system.at(31).title = title("Late", true);
    rig.system.at(20).title = None;
    rig.scan();
    assert_eq!(service(&rig, 31), "Late");
    assert_eq!(service(&rig, 21), "not-services");
    assert_eq!((rig.name(31), rig.name(21)), ("Late", "svchost"));
}

#[test]
fn threads_of_the_kernel_are_one_target() {
    let mut rig = Rig::new("", 100);
    rig.system.start(2, 0, "kthreadd").kernel = true;
    rig.system.start(3, 2, "kworker/0:0").kernel = true;
    // the kernel can start programs, and containers have processes whose parent is not to be seen
    rig.system.start(4, 3, "modprobe");
    rig.system.start(5, 0, "bash");
    rig.scan();
    assert_eq!(
        [2, 3, 4, 5].map(|id| rig.name(id)),
        ["kernel", "kernel", "kernel", "bash"]
    );
}

#[test]
fn a_manager_that_a_program_started_has_its_name() {
    let mut rig = Rig::new("", 100);
    rig.system.start(10, 1, "conmon");
    rig.system.start(11, 10, "tini");
    rig.system.start(12, 11, "app");
    rig.scan();
    assert_eq!((rig.name(11), rig.name(12)), ("conmon", "app"));
}

#[test]
fn children_stay_when_their_parent_ends() {
    let mut rig = Rig::new("", 100);
    rig.system.start(10, 1, "server");
    rig.system.start(11, 10, "worker");
    rig.system.start(12, 11, "helper");
    rig.scan();
    rig.system.processes.remove(&10);
    rig.system.at(11).parent = 1;
    rig.scan();
    assert_eq!((rig.name(11), rig.name(12)), ("server", "server"));
    // now it becomes another program
    rig.system.at(11).command = "other".into();
    rig.system.at(11).command_line = "other".into();
    rig.scan();
    assert_eq!((rig.name(11), rig.name(12)), ("other", "other"));
}

#[test]
fn a_group_of_a_user_has_the_processes_of_that_user() {
    let mut rig = Rig::new("", 100);
    rig.system.start(10, 1, "server").status.user = 4_000_000_000;
    rig.scan();
    let users = &rig.families.users.targets;
    let user = users
        .iter()
        .find(|user| &*user.name == "4000000000")
        .unwrap();
    assert_eq!(user.usage.processes, 1);
}

#[test]
fn a_file_that_two_have_open_counts_once_for_a_target() {
    let mut rig = Rig::new("", 100);
    rig.system.start(10, 1, "server").files = vec!["/a".into(), "/b".into()];
    rig.system.start(11, 10, "worker").files = vec!["/a".into(), "socket:[1]".into()];
    rig.system.start(12, 1, "other").files = vec!["/a".into()];
    rig.scan();
    let files = rig.app(10).usage.files;
    assert_eq!(
        (
            files.of(FileKind::File as usize),
            files.of(FileKind::Socket as usize)
        ),
        (2, 1)
    );
    assert_eq!(rig.app(12).usage.files.of(FileKind::File as usize), 1);
}

#[test]
fn who_waited_in_other_gets_the_next_free_target() {
    let mut rig = Rig::new("", 2);
    rig.system.start(10, 1, "one");
    rig.system.start(11, 1, "two");
    rig.scan();
    assert_eq!((rig.name(10), rig.name(11)), ("one", "other"));
    rig.system.processes.remove(&10);
    for _ in 0..3 {
        rig.scan();
    }
    assert_eq!(rig.name(11), "two");
}

// users have other numbers on Windows, and no groups
#[cfg(unix)]
#[test]
fn a_user_whose_name_comes_late_gets_a_new_target() {
    static HANGS: std::sync::Mutex<()> = std::sync::Mutex::new(());
    fn slow(id: u32) -> std::io::Result<Option<String>> {
        drop(HANGS.lock());
        Ok((id != 7).then(|| format!("user{id}")))
    }
    let guard = HANGS.lock().unwrap();
    let mut rig = Rig::new("", 100);
    rig.names.users = user_names::Names::asking(slow).into();
    // the user 7 has no name
    rig.system.start(9, 1, "a").status.user = 7;
    let users = |rig: &Rig| {
        let targets = &rig.families.users.targets;
        let names = targets.iter().map(|user| user.chart_name.to_string());
        names.collect::<Vec<_>>()
    };
    rig.scan();
    let mut first = users(&rig);
    first.sort();
    assert_eq!(first, ["0", "7"]);
    drop(guard);
    nd_test::wait_until("the name of the user 0", || {
        rig.scan();
        users(&rig).contains(&"user0".into())
    });
    // for what must not happen: the late answer about 7 makes no new target. A short look can only miss that
    for _ in 0..50 {
        rig.scan();
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    let mut last = users(&rig);
    last.sort();
    assert_eq!(last, ["7", "user0"]);
}

/// On Windows a name can be known only to a server that is gone.
#[test]
fn a_name_that_nobody_tells_holds_up_no_scan() {
    static SERVER: Mutex<()> = Mutex::new(());
    fn ask(id: u32) -> io::Result<Option<String>> {
        drop(SERVER.lock());
        Ok(Some(format!("user{id}")))
    }
    let gone = SERVER.lock().unwrap();
    let mut rig = Rig::new("", 100);
    rig.names.users = Names::asking(ask).into();
    let start = Instant::now();
    // so many that to wait in each scan would take minutes
    for id in 2..100 {
        rig.system.start(id, 1, "program").status.user = id;
        rig.scan();
    }
    // the first scan waits for a moment, and the others know better
    assert!(start.elapsed() < nd_test::LIMIT);
    assert_eq!(rig.user(2), "2");
    drop(gone);
    nd_test::wait_until("the name of the user 2", || {
        rig.scan();
        rig.user(2) == "user2"
    });
}

#[test]
fn a_group_of_the_system_comes_before_the_own_name() {
    let mut rig = Rig::new("sql: mysqld*\n", 100);
    rig.system.start(10, 1, "helper-of-app").group = Some("Maker".into());
    rig.system.start(11, 10, "child").group = Some("Other".into());
    rig.system.start(20, 1, "mysqld").group = Some("system".into());
    rig.system.start(30, 1, "plain");
    rig.system.start(40, 1, "kernel").group = Some("system".into());
    rig.system.at(40).kernel = true;
    // the script says more than where the interpreter is
    let script = rig.system.start(50, 1, "python3");
    script.group = Some("system".into());
    let path = match cfg!(windows) {
        true => r"C:\Windows\System32\drivers\etc\hosts",
        false => "/etc/hosts",
    };
    script.command_line = format!("python3\0{path}\0");
    rig.scan();
    assert_eq!((rig.name(10), rig.name(11)), ("Maker", "Maker"));
    assert_eq!((rig.name(20), rig.name(30)), ("sql", "plain"));
    assert_eq!((rig.name(40), rig.name(50)), ("kernel", "hosts"));

    // one that ends has no path any more, and another program has another one
    rig.system.at(10).group = None;
    for _ in 0..40 {
        rig.scan();
    }
    assert_eq!(rig.name(10), "Maker");
    let other = rig.system.at(10);
    (other.command, other.command_line) = ("other".into(), "other".into());
    rig.scan();
    assert_eq!(rig.name(10), "other");
}

#[test]
fn a_group_that_comes_late_is_taken_at_once() {
    let mut rig = Rig::new("", 100);
    let held = std::sync::Arc::new(std::sync::Mutex::new(()));
    let guard = held.lock().unwrap();
    let process = rig.system.start(10, 1, "helper");
    (process.group, process.group_held) = (Some("Maker".into()), Some(held.clone()));
    rig.scan();
    assert_eq!(rig.name(10), "helper");
    drop(guard);
    nd_test::wait_until("the late group", || rig.scanner.waiting_for_groups() == 0);
    // the next scan asks again, not only the one whose turn it is, 30 scans later
    rig.scan();
    assert_eq!(rig.name(10), "Maker");
}
