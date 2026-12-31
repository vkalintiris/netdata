// SPDX-License-Identifier: GPL-3.0-or-later

use super::*;
use crate::{
    counters::{Faults, Io},
    files::FileKind,
    system::fake::Fake,
};

fn faults(minor: u64) -> Effort {
    Effort {
        faults: Faults { minor, major: 0 },
        ..Effort::default()
    }
}

struct Rig {
    system: Fake,
    scanner: Scanner,
    app_groups: AppGroups,
}

impl Rig {
    /// `init` with a shell, of which all tests make something. Seen once already.
    fn new() -> Self {
        let mut system = Fake::default();
        system.start(1, 0, "init");
        system.start(10, 1, "shell").own = faults(1000);
        let mut rig = Self {
            system,
            scanner: Scanner::new(Some(OpenFiles::new(60, 1))),
            app_groups: AppGroups::parse(""),
        };
        rig.scan();
        rig
    }

    fn scan(&mut self) {
        self.scanner
            .scan(&mut self.system, &self.app_groups)
            .unwrap();
    }

    /// The faults that charts show of a process, own and of children, in events and not in a rate.
    fn shown(&self, id: u32) -> (u64, u64) {
        let process = self.scanner.table.get(id).unwrap();
        let grown = process.grown();
        (grown.own.faults.minor, grown.children.faults.minor)
    }
}

/// How many descriptors these processes have.
fn counts(rig: &Rig, ids: &[u32]) -> Vec<u64> {
    let process = |id: &u32| rig.scanner.table.get(*id).unwrap();
    let count = |id| process(id).descriptors.counts.sum();
    ids.iter().map(count).collect()
}

#[test]
fn what_was_done_before_we_came_is_not_shown() {
    let rig = Rig::new();
    assert_eq!(
        rig.scanner.table.get(10).unwrap().rates,
        Counters::default()
    );
}

#[test]
fn a_child_that_ended_is_not_shown_twice() {
    let mut rig = Rig::new();
    rig.system.start(20, 10, "worker").own = faults(50);
    rig.scan();
    assert_eq!(rig.shown(20), (50, 0));

    // it did 5 more, ended, and the shell took note
    rig.system.processes.remove(&20);
    rig.system.at(10).children = faults(55);
    rig.scan();
    assert_eq!(rig.shown(10), (0, 5));
    assert!(!rig.scanner.table.has(20));
}

#[test]
fn a_child_that_we_never_saw_is_shown_with_its_parent() {
    let mut rig = Rig::new();
    rig.system.at(10).children = faults(30);
    rig.scan();
    assert_eq!(rig.shown(10), (0, 30));
}

#[test]
fn a_family_that_ends_together_settles_with_who_is_left() {
    let mut rig = Rig::new();
    rig.system.start(20, 10, "worker").own = faults(50);
    rig.system.start(30, 20, "helper").own = faults(7);
    rig.scan();
    rig.system.processes.remove(&20);
    rig.system.processes.remove(&30);
    // the worker took note of the helper, and the shell of both
    rig.system.at(10).children = faults(60);
    rig.scan();
    assert_eq!(rig.shown(10), (0, 3));
}

#[test]
fn an_id_that_is_used_again_is_another_process() {
    let mut rig = Rig::new();
    rig.system.start(20, 10, "worker").own = faults(50);
    rig.system.at(20).files = vec!["/a".into()];
    rig.scan();
    rig.system.start(20, 1, "other").own = faults(9);
    rig.system.at(20).started = 77;
    rig.system.at(10).children = faults(50);
    rig.scan();
    assert_eq!(rig.shown(10), (0, 0));
    assert_eq!(rig.shown(20), (9, 0));
    let process = rig.scanner.table.get(20).unwrap();
    assert_eq!(process.name(), "other");
    assert_eq!(rig.scanner.table.parent_of(process).unwrap().id, 1);
    assert_eq!(rig.scanner.files.as_ref().unwrap().len(), 0);
}

#[test]
fn files_of_ended_processes_are_forgotten() {
    let mut rig = Rig::new();
    let process = rig.system.start(20, 10, "worker");
    process.files = vec!["/a".into(), "pipe:[1]".into(), "/a".into()];
    process.limit = Some(6);
    rig.scan();
    let process = rig.scanner.table.get(20).unwrap();
    assert_eq!(process.descriptors.counts.sum(), 3);
    assert_eq!(process.files_limit.percent, 50.0);
    assert_eq!(rig.scanner.files.as_ref().unwrap().len(), 2);
    rig.system.processes.remove(&20);
    rig.scan();
    assert_eq!(rig.scanner.files.as_ref().unwrap().len(), 0);
}

#[test]
fn a_program_that_starts_another_has_a_new_name() {
    let mut rig = Rig::new();
    assert_eq!(rig.scanner.table.get(10).unwrap().name(), "shell");
    rig.system.at(10).command = "server".into();
    rig.system.at(10).command_line = "/bin/server -d".into();
    rig.scan();
    let process = rig.scanner.table.get(10).unwrap();
    assert!(process.renamed);
    assert_eq!(
        (process.name(), &*process.identity.command_line),
        ("server", &b"/bin/server -d"[..])
    );
    rig.scan();
    assert!(!rig.scanner.table.get(10).unwrap().renamed);
}

#[test]
fn arguments_are_read_again_after_some_time() {
    let mut rig = Rig::new();
    rig.system.at(10).command_line = "shell: new title".into();
    for _ in 0..COMMAND_LINE_EVERY {
        rig.scan();
    }
    let process = rig.scanner.table.get(10).unwrap();
    assert_eq!(&*process.identity.command_line, b"shell: new title");
}

#[test]
fn a_new_process_that_moves_to_a_cgroup_is_followed() {
    let mut rig = Rig::new();
    rig.system.start(20, 10, "worker").cgroup = "/start".into();
    rig.scan();
    rig.system.at(20).cgroup = "/docker/1".into();
    rig.scan();
    let process = rig.scanner.table.get(20).unwrap();
    assert_eq!(process.cgroup.as_deref(), Some("/docker/1"));
}

#[test]
fn a_disk_usage_that_cannot_be_read_is_none() {
    let mut rig = Rig::new();
    let io = Io {
        physical_read: 500,
        ..Io::default()
    };
    rig.system.at(10).io = Some(io);
    rig.scan();
    assert_ne!(rig.scanner.table.get(10).unwrap().rates.io.physical_read, 0);
    rig.system.at(10).io = None;
    rig.scan();
    assert_eq!(rig.scanner.table.get(10).unwrap().rates.io, Io::default());
}

/// Old kernels let who asks wait until the program that a process starts is found.
#[test]
fn a_process_that_starts_a_program_for_ever_holds_up_nobody() {
    let mut rig = Rig::new();
    let io = |physical_read| {
        Some(Io {
            physical_read,
            ..Io::default()
        })
    };
    let read = |rig: &Rig, id| rig.scanner.table.get(id).unwrap().rates.io.physical_read;
    rig.system.at(10).io = io(100);
    let process = rig.system.start(20, 1, "starter");
    process.io = io(100);
    process.status.user = 7;
    rig.scan();

    let starting = std::sync::Arc::new(std::sync::Mutex::new(()));
    let guard = starting.lock().unwrap();
    rig.system.at(20).starting = Some(starting.clone());
    let start = std::time::Instant::now();
    for scan in 2..50 {
        rig.system.at(10).io = io(scan * 100);
        rig.system.at(20).io = io(scan * 100);
        rig.scan();
        assert_ne!(read(&rig, 10), 0);
        assert_eq!(read(&rig, 20), 0);
    }
    assert!(start.elapsed() < std::time::Duration::from_secs(3));

    // it has its program: what was missed is spread over the time that it took
    drop(guard);
    while read(&rig, 20) == 0 {
        rig.scan();
    }
    assert!(!rig.scanner.table.get(20).unwrap().io_silent);
    let most = 4900.0 * crate::counters::DETAIL as f64 / 0.2;
    assert!((read(&rig, 20) as f64) < most);
}

#[test]
fn states_are_counted() {
    let mut rig = Rig::new();
    rig.system.at(10).state = State::Running;
    rig.scan();
    let expected = States {
        running: 1,
        sleeping: 1,
        ..States::default()
    };
    assert_eq!(rig.scanner.states, expected);
}

#[test]
fn a_process_with_too_many_files_is_left_out_for_some_time() {
    let mut rig = Rig::new();
    let paths = |from: u32| (from..from + 4).map(|n| format!("/{n}")).collect();
    rig.system.at(1).files = paths(0);
    rig.system.at(10).files = paths(4);
    rig.scanner.files.as_mut().unwrap().most = 8;
    rig.scan();
    assert_eq!(
        rig.scanner
            .table
            .get(10)
            .unwrap()
            .descriptors
            .counts
            .of(FileKind::File as usize),
        4
    );
    rig.system.start(11, 1, "more").files = paths(8);
    rig.scan();
    assert_eq!(counts(&rig, &[1, 10, 11]).iter().sum::<u64>(), 8);

    // one has more than the others
    let mut rig = Rig::new();
    rig.system.at(1).files = paths(0);
    rig.system.at(10).files = (4..10).map(|n| format!("/{n}")).collect();
    rig.scanner.files.as_mut().unwrap().most = 8;
    for _ in 0..2 {
        rig.scan();
        assert_eq!(counts(&rig, &[1, 10]), [4, 0]);
    }

    // it has less now, and its time is over
    rig.system.at(10).files = paths(4);
    rig.scanner.table.get_mut(10).unwrap().files_from = now();
    rig.scan();
    assert_eq!(counts(&rig, &[1, 10]), [4, 4]);
}

#[test]
fn descriptors_of_one_file_have_a_limit_too() {
    let mut rig = Rig::new();
    rig.system.at(1).files = vec!["/a".into()];
    rig.system.at(10).files = vec!["/a".into(); 9];
    rig.scanner.files.as_mut().unwrap().most = 8;
    rig.scan();
    assert_eq!(counts(&rig, &[1, 10]), [1, 0]);

    // many processes with not too many each
    for id in 20..40 {
        rig.system.start(id, 1, "copy").files = vec!["/a".into(); 8];
    }
    rig.scan();
    let table = &rig.scanner.table;
    let sum: usize = table.iter().map(|p| p.descriptors.len()).sum();
    assert_eq!(sum, 1 + 9 * 8);
}

#[test]
fn a_process_that_gives_no_arguments_is_asked_once() {
    let mut rig = Rig::new();
    let process = rig.system.start(20, 1, "strange");
    process.silent = true;
    process.status.user = 7;
    rig.system.start(21, 1, "usual").command_line = "usual -x".into();
    rig.scan();
    let line = |rig: &Rig, id| rig.scanner.table.get(id).unwrap().identity.clone();
    assert_eq!(&*line(&rig, 20).name, "strange");
    assert_eq!(&*line(&rig, 21).command_line, b"usual -x");

    // later nobody waits for it, whatever it is called
    let start = std::time::Instant::now();
    for scan in 0..COMMAND_LINE_EVERY {
        rig.system.at(20).command = format!("strange{scan}");
        rig.scan();
        assert_eq!(*line(&rig, 20).name, *format!("strange{scan}"));
    }
    assert!(start.elapsed() < std::time::Duration::from_secs(3));

    // another process has the id now
    let process = rig.system.start(20, 1, "good");
    process.started = 9;
    process.command_line = "good -y".into();
    rig.scan();
    assert_eq!(&*line(&rig, 20).command_line, b"good -y");
}

#[test]
fn arguments_for_which_there_was_no_time_are_read_later() {
    let mut rig = Rig::new();
    for id in 20..25 {
        let process = rig.system.start(id, 1, "strange");
        process.silent = true;
        process.status.user = id;
    }
    rig.system.start(30, 1, "a-server-with-a-name").parent = 1;
    let name = |rig: &Rig| rig.scanner.table.get(30).unwrap().name().to_string();
    rig.scan();
    assert_eq!(name(&rig), "a-server-with-a");
    for _ in 0..3 {
        rig.scan();
    }
    assert_eq!(name(&rig), "a-server-with-a-name");
}
