// SPDX-License-Identifier: GPL-3.0-or-later
//! Whole collections against a made-up `/proc`, with the real reader program in its sandbox.

use std::fs;
use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
use std::path::PathBuf;
use std::time::Duration;

use apps_jvm::{Monitor, Options, Parent, Process, ReaderProgram, Report, function_access};
use nd_test::{LIMIT, wait_for, wait_until};
use netdata_plugin_types::HttpAccess;
use rustix::fs::{CWD, FileType, Mode, major, minor, mknodat};
use serde_json::Value;

/// A PerfData file with the live thread count, the class counts and the JVM's clock.
fn perfdata(threads: u64, ticks: u64) -> Vec<u8> {
    let mut file = vec![0; 32];
    file[..8].copy_from_slice(&[0xca, 0xfe, 0xc0, 0xc0, 1, 2, 0, 1]);
    file[24] = 32;
    let entries = [
        ("java.threads.live", threads, 1u8, 3u8),
        ("java.cls.loadedClasses", 100, 4, 2),
        ("java.cls.sharedLoadedClasses", 5, 4, 2),
        ("sun.os.hrt.ticks", ticks, 3, 2),
    ];
    for (name, value, units, variability) in entries {
        let data = (20 + name.len() + 1).next_multiple_of(8);
        let start = file.len();
        file.resize(start + data + 8, 0);
        let entry = &mut file[start..];
        entry[..4].copy_from_slice(&((data + 8) as u32).to_le_bytes());
        entry[4..8].copy_from_slice(&20u32.to_le_bytes());
        entry[12] = b'J';
        entry[14] = units;
        entry[15] = variability;
        entry[16..20].copy_from_slice(&(data as u32).to_le_bytes());
        entry[20..20 + name.len()].copy_from_slice(name.as_bytes());
        entry[data..].copy_from_slice(&value.to_le_bytes());
    }
    let used = file.len() as u32;
    file[8..12].copy_from_slice(&used.to_le_bytes());
    file[28] = entries.len() as u8;
    file
}

struct Host {
    dir: tempfile::TempDir,
    uid: u32,
    monitor: Monitor,
}

const PID: u32 = 4242;

impl Host {
    fn new(reader: &str) -> Host {
        let dir = tempfile::tempdir().unwrap();
        let proc = dir.path().join("proc");
        fs::create_dir_all(proc.join("sys/kernel/random")).unwrap();
        fs::write(proc.join("sys/kernel/random/boot_id"), "0-1-2\n").unwrap();
        fs::write(proc.join("stat"), "cpu 1\nbtime 1700000000\n").unwrap();
        let monitor = Monitor::new(Options {
            interval: Duration::from_secs(1),
            proc_root: proc,
            reader: ReaderProgram::Unchecked(reader.into()),
        })
        .unwrap();
        Host {
            dir,
            uid: rustix::process::getuid().as_raw(),
            monitor,
        }
    }

    fn task(&self, pid: u32) -> PathBuf {
        self.dir.path().join(format!("proc/{pid}"))
    }

    fn file(&self, pid: u32) -> PathBuf {
        self.dir
            .path()
            .join(format!("root{pid}/tmp/hsperfdata_app/7"))
    }

    /// Writes the records of one JVM that is PID 7 in its own namespace.
    fn jvm_as(&self, pid: u32, content: &[u8]) {
        let task = self.task(pid);
        let file = self.file(pid);
        fs::create_dir_all(&task).unwrap();
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::set_permissions(file.parent().unwrap(), fs::Permissions::from_mode(0o755)).unwrap();
        fs::write(&file, content).unwrap();
        fs::set_permissions(&file, fs::Permissions::from_mode(0o600)).unwrap();
        let _ = symlink(
            self.dir.path().join(format!("root{pid}")),
            task.join("root"),
        );
        let stat = format!("{pid} (java) S 1{} 500 0\n", " 0".repeat(17));
        fs::write(task.join("stat"), stat).unwrap();
        let uid = self.uid;
        let status = format!("Uid:\t{uid}\t{uid}\t{uid}\t{uid}\nNSpid:\t{pid}\t7\n");
        fs::write(task.join("status"), status).unwrap();
        let meta = fs::metadata(&file).unwrap();
        let maps = format!(
            "10000-{:x} rw-s 00000000 {:x}:{:x} {} /tmp/hsperfdata_app/7\n",
            0x10000 + meta.len(),
            major(meta.dev()),
            minor(meta.dev()),
            meta.ino()
        );
        fs::write(task.join("maps"), maps).unwrap();
    }

    fn jvm(&self, content: &[u8]) {
        self.jvm_as(PID, content);
    }

    /// A JVM whose map never arrives: whoever opens it waits.
    fn hanging_jvm(&self, pid: u32) {
        self.jvm_as(pid, &perfdata(1, 1));
        let maps = self.task(pid).join("maps");
        fs::remove_file(&maps).unwrap();
        mknodat(CWD, &maps, FileType::Fifo, Mode::from_raw_mode(0o600), 0).unwrap();
    }

    /// One collection of these JVMs.
    fn collect_all(&mut self, pids: &[u32], seconds: u64) -> Report {
        let namespaces: Vec<[u32; 2]> = pids.iter().map(|&pid| [pid, 7]).collect();
        let processes: Vec<Process<'_>> = pids
            .iter()
            .zip(&namespaces)
            .map(|(&pid, namespace_pids)| Process {
                pid,
                ppid: 1,
                start_ticks: 500,
                uid: self.uid,
                state: 'S',
                command: "java",
                cgroup: "/system.slice/orders.service",
                rss_bytes: Some(4096),
                parent: Some(Parent {
                    pid: 1,
                    start_ticks: 1,
                    command: "systemd",
                    cgroup: "/init.scope",
                    namespace_pids: &[1],
                }),
                command_line: b"java\0-jar\0orders.jar\0",
                // in a PID namespace of its own it is not the main process of the service: it
                // has the service's label but is keyed by the process, after three collections
                namespace_pids,
                container: None,
            })
            .collect();
        self.monitor
            .collect_at(&processes, true, Duration::from_secs(seconds))
    }

    /// One collection, then waits for the reads it asked for: the next one has them.
    fn collect(&mut self, seconds: u64) -> Report {
        let report = self.collect_all(&[PID], seconds);
        self.wait_for_reads(0);
        report
    }

    /// Waits until only `hanging` JVMs are queued or being read.
    fn wait_for_reads(&self, hanging: usize) {
        wait_until("the reads", || self.monitor.unfinished() == hanging);
    }

    fn rows(&self, seconds: u64) -> Vec<impl Fn(&str) -> Value + use<>> {
        let reply = self.monitor.table().answer_at(
            "jvm",
            function_access(),
            false,
            Duration::from_secs(seconds),
        );
        assert_eq!(reply.status, 200);
        let body: Value = serde_json::from_str(&reply.body).unwrap();
        let data = body["data"].as_array().unwrap().clone();
        data.into_iter()
            .map(|row| {
                let columns = body["columns"].clone();
                move |column: &str| {
                    let index = columns[column]["index"].as_u64().unwrap() as usize;
                    row[index].clone()
                }
            })
            .collect()
    }

    fn row(&self, seconds: u64) -> impl Fn(&str) -> Value + use<> {
        self.rows(seconds).remove(0)
    }
}

fn values(report: &Report, name: &str) -> Vec<(&'static str, u64)> {
    let chart = report.charts.iter().find(|c| c.def.name == name);
    chart.map(|c| c.values.clone()).unwrap_or_default()
}

const READER: &str = env!("CARGO_BIN_EXE_apps-jvm-reader");

#[test]
fn a_jvm_is_read_through_the_sandboxed_reader() {
    let mut host = Host::new(READER);
    for second in 1..=3 {
        host.jvm(&perfdata(9, second));
        let report = host.collect(second);
        assert!(report.function);
        // the first collection only asks: no reader has started yet
        assert_eq!(
            state(&report),
            if second == 1 { "offline" } else { "online" }
        );
        let threads = values(&report, "platform_threads");
        if second < 3 {
            assert_eq!(threads, [], "not seen often enough");
        } else {
            assert_eq!(threads, [("live", 9)]);
            assert_eq!(values(&report, "classes_loaded"), [("loaded", 105)]);
            let chart = report
                .charts
                .iter()
                .find(|c| c.def.name == "platform_threads");
            let read_at = chart.unwrap().read_at.unwrap();
            assert!(read_at.elapsed().unwrap() < LIMIT);
            assert_eq!(values(&report, "coverage")[1], ("partial", 1));
        }
    }
    let row = host.row(3);
    assert_eq!(row("Status"), "Partial");
    assert_eq!(row("Workload"), "orders.service");
    assert_eq!(row("LiveThreads"), 9);
    assert_eq!(row("RSS"), 4096);
    assert_eq!(row("HeapUsed"), Value::Null);
    assert_eq!(row("Progress"), "Advancing");
    // 500 ticks after boot
    let ticks = rustix::param::clock_ticks_per_second();
    assert_eq!(row("Started"), 1_700_000_000_000 + 500_000 / ticks);
    assert!(row("ID").as_str().unwrap().starts_with('p'));

    // later, the same collection is history
    let old = host.row(10);
    assert_eq!(old("Status"), "Unconfirmed");
    assert_eq!(old("LiveThreads"), Value::Null);
}

#[test]
fn a_stopped_clock_and_a_damaged_file_give_no_values() {
    let mut host = Host::new(READER);
    host.jvm(&perfdata(9, 50));
    for second in 1..=3 {
        host.collect(second);
    }
    // the clock has not moved for a lifetime and a half
    let report = host.collect(4);
    assert_eq!(values(&report, "platform_threads"), []);
    assert_eq!(values(&report, "coverage")[5], ("expired", 1));
    assert_eq!(host.row(4)("Read"), "Stalled");

    let mut damaged = perfdata(9, 60);
    damaged[28] = 200;
    host.jvm(&damaged);
    host.collect(5);
    let report = host.collect(6);
    assert_eq!(values(&report, "platform_threads"), []);
    assert_eq!(host.row(6)("Read"), "Malformed");

    fs::remove_file(host.file(PID)).unwrap();
    host.collect(7);
    host.collect(8);
    assert_eq!(host.row(8)("Read"), "No file");
    let failures = values(&host.collect(9), "reader_failures");
    assert!(failures.iter().all(|v| v.1 == 0));
}

#[test]
fn the_last_jvm_leaves_and_the_host_charts_follow() {
    let mut host = Host::new(READER);
    for second in 1..=3 {
        host.jvm(&perfdata(9, second));
        host.collect(second);
    }
    let gone = host.collect_all(&[], 4);
    assert!(gone.function);
    assert!(gone.charts.iter().any(|c| c.obsolete && c.jvm.is_some()));
    let still = host.monitor.collect_at(&[], false, Duration::from_secs(40));
    assert!(still.function, "an incomplete collection proves no absence");
    let idle = host.monitor.collect_at(&[], true, Duration::from_secs(41));
    assert!(!idle.function);
    let ended: Vec<_> = idle.charts.iter().filter(|c| c.obsolete).collect();
    assert_eq!(ended.len(), 5);
    let quiet = host.monitor.collect_at(&[], true, Duration::from_secs(42));
    assert_eq!(quiet, Report::default());

    let back = host.collect(43);
    assert!(back.function && back.charts.iter().all(|c| c.define));
}

#[test]
fn a_reader_that_is_not_ours_is_told_apart() {
    // one that greets on its socket with something else
    let dir = tempfile::tempdir().unwrap();
    let other = dir.path().join("other-reader");
    fs::write(&other, "#!/bin/sh\nprintf 'version 1' >&0\n").unwrap();
    fs::set_permissions(&other, fs::Permissions::from_mode(0o700)).unwrap();
    let other = other.to_str().unwrap();

    for (program, state) in [("/bin/false", 2), ("/does/not/exist", 2), (other, 3)] {
        let mut host = Host::new(program);
        host.jvm(&perfdata(9, 1));
        host.collect(1);
        let report = host.collect(2);
        assert_eq!(values(&report, "reader")[state].1, 1, "{program}");
        assert!(values(&report, "reader_failures")[3].1 >= 1, "{program}");
    }
}

#[test]
fn the_function_wants_a_user_with_access() {
    let host = Host::new(READER);
    let table = host.monitor.table();
    let denied = table.answer("jvm", HttpAccess::SIGNED_ID, false);
    assert_eq!(denied.status, 403);
    assert_eq!(
        table.answer("jvm now", function_access(), false).status,
        400
    );
    assert_eq!(table.answer("jvm", function_access(), true).status, 400);
    let info = table.answer("jvm info", function_access(), false);
    assert_eq!(info.status, 200);
    let body: Value = serde_json::from_str(&info.body).unwrap();
    assert_eq!(body["type"], "table");
    assert_eq!(body.get("data"), None);
}

/// The state that a report gives for the readers.
fn state(report: &Report) -> &'static str {
    let states = values(report, "reader");
    states.iter().find(|s| s.1 == 1).map_or("", |s| s.0)
}

#[test]
fn a_hanging_jvm_delays_nobody() {
    nd_test::in_time("collections that do not wait", || {
        // opening its map never ends, so a collection that waited for it would not return
        let mut host = Host::new(READER);
        let healthy = 5000;
        host.hanging_jvm(PID);
        for second in 1..=6 {
            host.jvm_as(healthy, &perfdata(9, second));
            let report = host.collect_all(&[PID, healthy], second);
            if second >= 3 {
                assert_eq!(
                    values(&report, "platform_threads"),
                    [("live", 9)],
                    "{second}"
                );
            }
            // the other reader has read the healthy one
            host.wait_for_reads(1);
        }

        // both lanes hang: no reader is left, and the collections still do not wait
        host.hanging_jvm(PID + 1);
        let all = [PID, PID + 1, healthy];
        host.collect_all(&all, 7);
        // a read counts as hanging when it is old enough
        let report = wait_for("both readers to be lost", || {
            Some(host.collect_all(&all, 8)).filter(|report| state(report) == "lost")
        });
        let rows = host.rows(8);
        assert_eq!(rows[0]("Read"), "Lost");
        assert_eq!(values(&report, "coverage")[5], ("expired", 2));
    });
}

#[test]
fn a_reader_that_does_not_answer_is_given_up() {
    // greets as the reader does, then never answers
    let dir = tempfile::tempdir().unwrap();
    let slow = dir.path().join("slow-reader");
    let greeting: String = apps_jvm::wire::hello()
        .iter()
        .map(|byte| format!("\\{byte:03o}"))
        .collect();
    let script = format!("#!/bin/sh\nprintf '{greeting}' >&0\nexec /bin/sleep 3\n");
    fs::write(&slow, script).unwrap();
    fs::set_permissions(&slow, fs::Permissions::from_mode(0o700)).unwrap();

    let mut host = Host::new(slow.to_str().unwrap());
    host.jvm(&perfdata(9, 1));
    host.collect(1);
    let report = host.collect_all(&[PID], 2);
    assert_eq!(values(&report, "reader_failures")[0], ("timeouts", 1));
    assert_eq!(state(&report), "lost");
    assert_eq!(values(&report, "coverage")[5], ("expired", 1));
}
