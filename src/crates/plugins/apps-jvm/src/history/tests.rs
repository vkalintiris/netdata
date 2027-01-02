// SPDX-License-Identifier: GPL-3.0-or-later
use super::*;
use crate::perfdata::Signal;
use crate::report::{Parent, Process};

fn owner(pid: u32) -> Owner {
    Owner {
        pid,
        start_ticks: u64::from(pid) * 100,
        uid: 1000,
    }
}

/// The main process of `unit`, or a process of its own.
fn jvm(pid: u32, unit: Option<&str>, sightings: u32) -> Candidate {
    let cgroup = unit.map_or_else(|| "/".to_owned(), |u| format!("/system.slice/{u}"));
    let pids = [pid];
    let process = Process {
        pid,
        ppid: 1,
        start_ticks: owner(pid).start_ticks,
        uid: 1000,
        state: 'S',
        command: "java",
        cgroup: &cgroup,
        rss_bytes: None,
        command_line: b"",
        namespace_pids: &pids,
        parent: Some(Parent {
            pid: 1,
            start_ticks: 1,
            command: "systemd",
            cgroup: "/init.scope",
            namespace_pids: &[1],
        }),
        container: None,
    };
    Candidate {
        owner: owner(pid),
        role: crate::identity::role(&process, None),
        sightings,
    }
}

fn reading() -> Reading {
    Reading {
        heap_used_bytes: Signal::Present(10),
        young_collections: Signal::Present(1),
        live_threads: Signal::Present(2),
        ..Reading::default()
    }
}

struct Host {
    histories: Histories,
    now: Duration,
}

impl Host {
    fn new() -> Host {
        Host {
            histories: Histories::new("boot".into(), 100),
            now: Duration::from_secs(1),
        }
    }

    /// One complete collection in which every JVM is readable.
    fn collect(&mut self, jvms: &[Candidate]) -> (Vec<Chart>, Vec<(Admission, Option<Key>)>) {
        let mut charts = self.histories.retire(jvms);
        let mut selections = Vec::new();
        for index in 0..jvms.len() {
            let selection = self.histories.select(jvms, index, true, true, self.now);
            if selection.admission == Admission::Admitted {
                let labels = jvms[index].role.labels(17);
                charts.extend(
                    self.histories
                        .publish(&selection, &reading(), labels)
                        .charts,
                );
            }
            selections.push((selection.admission, selection.key));
        }
        (charts, selections)
    }
}

#[test]
fn a_service_keeps_its_charts_over_a_restart() {
    let mut host = Host::new();
    let (charts, selections) = host.collect(&[jvm(10, Some("a.service"), 1)]);
    let key = selections[0].1.clone().unwrap();
    assert!(key.starts_with('s'));
    let heap = &charts[0];
    assert!(heap.define && !heap.obsolete);
    assert_eq!(heap.id(), format!("jvm.{key}_heap_used"));
    assert_eq!(heap.values, [("estimated", 10)]);
    assert_eq!(
        heap.labels,
        [
            ("jvm_id", key.clone()),
            ("service_name", "a.service".into())
        ]
    );
    let names: Vec<_> = charts.iter().map(|c| c.def.name).collect();
    assert_eq!(
        names,
        [
            "heap_used",
            "collections",
            "platform_threads",
            "process_start_time"
        ]
    );
    assert_eq!(charts[1].values, [("young", 1)]);
    // 1000 ticks at 100 per second, in milliseconds
    assert_eq!(charts[3].values, [("started", 10_000)]);

    let (charts, selections) = host.collect(&[jvm(20, Some("a.service"), 1)]);
    assert_eq!(selections[0].1.as_deref(), Some(key.as_str()));
    assert!(charts.iter().all(|c| !c.define && !c.obsolete));

    let (charts, _) = host.collect(&[]);
    assert_eq!(charts.len(), 4);
    assert!(charts.iter().all(|c| c.obsolete && c.values.is_empty()));
}

#[test]
fn two_main_processes_contest_the_key() {
    let mut host = Host::new();
    let both = [jvm(10, Some("a.service"), 3), jvm(11, Some("a.service"), 3)];
    let (_, selections) = host.collect(&both);
    for (admission, key) in selections {
        assert_eq!(admission, Admission::Admitted);
        assert!(key.unwrap().starts_with('p'));
    }
}

#[test]
fn another_process_waits_to_be_seen_three_times() {
    let mut host = Host::new();
    for sightings in 1..3 {
        let (charts, selections) = host.collect(&[jvm(10, None, sightings)]);
        assert_eq!((charts.len(), selections[0].0), (0, Admission::Observing));
    }
    let (charts, selections) = host.collect(&[jvm(10, None, 3)]);
    let key = selections[0].1.clone().unwrap();
    assert!(key.starts_with('p') && !charts.is_empty());

    // it keeps its own key when it turns out to be the main process of a service
    let (charts, selections) = host.collect(&[jvm(10, Some("a.service"), 3)]);
    assert_eq!(selections[0].1.as_deref(), Some(key.as_str()));
    assert!(charts.iter().all(|c| c.define && !c.obsolete));
}

#[test]
fn a_move_to_another_service_ends_the_old_charts() {
    let mut host = Host::new();
    let (_, first) = host.collect(&[jvm(10, Some("a.service"), 3)]);
    let (charts, second) = host.collect(&[jvm(10, Some("b.service"), 3)]);
    assert_ne!(first[0].1, second[0].1);
    let ended = charts.iter().filter(|c| c.obsolete && c.jvm == first[0].1);
    assert_eq!(ended.count(), 4);
}

#[test]
fn nothing_is_created_without_a_reading() {
    let mut host = Host::new();
    let jvms = [jvm(10, Some("a.service"), 3)];
    let selection = host.histories.select(&jvms, 0, true, false, host.now);
    assert_eq!(selection.admission, Admission::AwaitingRead);
    assert!(host.histories.contexts(&selection.key.unwrap()).is_empty());
    assert!(!host.histories.holds(&jvms[0]));
}

#[test]
fn new_keys_are_limited_per_hour() {
    let mut host = Host::new();
    for pid in 0..MAX_NEW_PER_HOUR as u32 {
        let (_, selections) = host.collect(&[jvm(pid + 2, None, 3)]);
        assert_eq!(selections[0].0, Admission::Admitted);
    }
    let late = [jvm(1000, None, 3)];
    assert_eq!(host.collect(&late).1[0].0, Admission::Limited);
    host.now += HOUR;
    assert_eq!(host.collect(&late).1[0].0, Admission::Admitted);
}

#[test]
fn charts_are_limited() {
    let mut host = Host::new();
    let jvms: Vec<_> = (0..=MAX_HISTORIES as u32)
        .map(|p| jvm(p + 2, None, 3))
        .collect();
    let (_, selections) = host.collect(&jvms);
    assert_eq!(selections[MAX_HISTORIES].0, Admission::Limited);
}
