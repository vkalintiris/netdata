// SPDX-License-Identifier: GPL-3.0-or-later

use super::*;
use crate::counters::{Memory, Switches};

/// Linux 6.12.
const STAT: &[u8] = b"4242 (a) R (b c) S 17 4242 4242 0 -1 4194560 500 600 7 8 1100 220 33 44 20 0 9 0 123456 \
    232783872 5120 18446744073709551615 1 1 0 0 0 0 0 4096 17407 0 0 0 17 3 0 0 0 100 3 0 0 0 0 0 0 0\n";

#[test]
fn the_state_of_a_process_is_read() {
    let stat = stat(STAT, true).unwrap();
    // names can have parentheses and spaces
    assert_eq!(*stat.command, *b"a) R (b c");
    assert_eq!(
        (stat.state, stat.parent, stat.kernel),
        (State::Sleeping, 17, false)
    );
    assert_eq!((stat.threads, stat.started), (9, 123_456));
    let cpu = |user, system, guest| Cpu {
        user,
        system,
        guest,
    };
    assert_eq!(stat.own.cpu, cpu(1000, 220, 100));
    assert_eq!(stat.children.cpu, cpu(30, 44, 3));
    let faults = |minor, major| Faults { minor, major };
    assert_eq!(stat.own.faults, faults(500, 7));
    assert_eq!(stat.children.faults, faults(600, 8));
    // without the option the time of guests is that of the user
    assert_eq!(super::stat(STAT, false).unwrap().own.cpu, cpu(1100, 220, 0));
}

#[test]
fn an_old_kernel_has_a_shorter_line() {
    // Linux 2.6.18 ends before the times of guests
    let text = b"1 (init) S 0 1 1 0 -1 4194560 5 6 7 8 11 22 -1 44 15 0 1 0 5 10 20 30 1 1 0 0 0 0 0 4096 17407 0 0 0 0 1 0 0\n";
    let stat = stat(text, true).unwrap();
    assert_eq!((stat.own.cpu.user, stat.own.cpu.guest), (11, 0));
    // Linux 2.6.15 to 2.6.17 could count below zero
    assert_eq!(stat.children.cpu.user, 0);
}

#[test]
fn a_thread_of_the_kernel_is_known_by_its_flag() {
    let text = b"2 (kthreadd) S 0 0 0 0 -1 2129984 0 0 0 0 0 0 0 0 20 0 1 0 5 0 0 1 0 0\n";
    assert!(stat(text, false).unwrap().kernel);
}

#[test]
fn letters_are_states() {
    for (letter, state) in [
        ("R", State::Running),
        ("S", State::Sleeping),
        ("I", State::Other),
        ("D", State::Blocked),
        ("Z", State::Zombie),
        ("T", State::Stopped),
        ("t", State::Other),
        ("x", State::Other),
    ] {
        let text = format!("1 (a) {letter} 0 1 1 0 -1 0 0 0 0 0 0 0 0 0 20 0 1 0 5\n");
        assert_eq!(
            stat(text.as_bytes(), false).unwrap().state,
            state,
            "{letter}"
        );
    }
}

#[test]
fn half_a_line_is_no_state() {
    for length in [0, 5, 20, 40, STAT.len() - 1] {
        assert_eq!(stat(&STAT[..length], false), None, "{length}");
    }
}

const STATUS: &[u8] = b"Name:\tcat\nUmask:\t0022\nState:\tR (running)\nPid:\t7\nUid:\t1000\t1001\t1002\t1003\n\
    Gid:\t2000\t2001\t2002\t2003\nVmPeak:\t    9999 kB\nVmSize:\t    5000 kB\nVmHWM:\t    1800 kB\nVmRSS:\t    1700 kB\n\
    RssAnon:\t     100 kB\nRssFile:\t    1500 kB\nRssShmem:\t       4 kB\nVmSwap:\t       3 kB\nThreads:\t1\n\
    voluntary_ctxt_switches:\t12\nnonvoluntary_ctxt_switches:\t5\n";

#[test]
fn the_status_has_owner_and_memory() {
    let expected = Status {
        user: 1001,
        user_group: 2001,
        memory: Memory {
            virtual_size: 5000 * 1024,
            resident: 1700 * 1024,
            shared: 1504 * 1024,
            swap: 3 * 1024,
        },
        switches: Switches {
            voluntary: 12,
            involuntary: 5,
        },
        ..Status::default()
    };
    assert_eq!(status(STATUS), Some(expected));
}

#[test]
fn a_status_can_lack_most_lines() {
    // a zombie, and a thread of the kernel
    let zombie =
        status(b"Name:\ta\nState:\tZ (zombie)\nUid:\t0\t5\t0\t0\nGid:\t0\t6\t0\t0\nThreads:\t1\n")
            .unwrap();
    assert_eq!((zombie.user, zombie.user_group), (5, 6));
    assert_eq!(zombie.memory, Memory::default());
    // Linux 3.10 does not say which memory is shared
    let old = status(
        b"Uid:\t0\t0\t0\t0\nGid:\t0\t0\t0\t0\nVmSize:\t 10 kB\nVmRSS:\t 5 kB\nVmSwap:\t 0 kB\n",
    )
    .unwrap();
    assert_eq!((old.memory.resident, old.memory.shared), (5120, 0));
    assert_eq!(status(b"Name:\ta\n"), None);
    assert_eq!(status(b""), None);
}

#[test]
fn disk_usage_is_read() {
    let text = b"rchar: 1\nwchar: 2\nsyscr: 3\nsyscw: 4\nread_bytes: 5\nwrite_bytes: 6\ncancelled_write_bytes: 7\n";
    let expected = Io {
        logical_read: 1,
        logical_written: 2,
        read_calls: 3,
        write_calls: 4,
        physical_read: 5,
        physical_written: 6,
    };
    assert_eq!(io(text), expected);
}

#[test]
fn limits_are_read() {
    let text = b"Limit                     Soft Limit           Hard Limit           Units     \n\
        Max cpu time              unlimited            unlimited            seconds   \n\
        Max open files            1024                 524288               files     \n";
    assert_eq!(open_files_limit(text), Some(1024));
    let text = b"Max open files            unlimited            unlimited            files     \n";
    assert_eq!(open_files_limit(text), None);
}

#[test]
fn proportional_memory_is_one_line_of_many() {
    let text = b"55d0c5a3a000-7ffd1b9f5000 ---p 00000000 00:00 0    [rollup]\nRss:    1696 kB\nPss:     120 kB\nPss_Anon:   92 kB\n";
    assert_eq!(proportional_memory(text), Some(120 * 1024));
    assert_eq!(proportional_memory(b""), None);
}

#[test]
fn the_cgroup_of_version_2_wins() {
    assert_eq!(
        cgroup(b"0::/system.slice/a.service\n"),
        Some(&b"/system.slice/a.service"[..])
    );
    let both = b"5:memory:/m\n1:name=systemd:/s\n0::/unified\n";
    assert_eq!(cgroup(both), Some(&b"/unified"[..]));
    // a path can have colons
    assert_eq!(cgroup(b"0::/a:b\n"), Some(&b"/a:b"[..]));
}

#[test]
fn the_best_controller_of_version_1_wins() {
    let text = b"9:name=systemd:/s\n8:memory:/m\n7:blkio:/b\n6:cpu,cpuacct:/c\n5:pids:/p\n";
    assert_eq!(cgroup(text), Some(&b"/c"[..]));
    assert_eq!(
        cgroup(b"9:name=systemd:/s\n8:memory:/m\n7:blkio:/b\n"),
        Some(&b"/b"[..])
    );
    assert_eq!(
        cgroup(b"9:name=systemd:/s\n8:memory:/m\n"),
        Some(&b"/m"[..])
    );
    assert_eq!(cgroup(b"5:pids:/p\n9:name=systemd:/s\n"), Some(&b"/s"[..]));
    assert_eq!(cgroup(b"5:pids:/p\n"), Some(&b"/p"[..]));
    // `cpuacct2` is not `cpuacct`, and a path is absolute
    assert_eq!(
        cgroup(b"3:cpuacct2:/x\n4:memory:/m\n2:cpuacct:relative\n"),
        Some(&b"/m"[..])
    );
    assert_eq!(cgroup(b""), None);
    assert_eq!(cgroup(b"garbage\n"), None);
}

#[test]
fn the_time_of_all_processors_is_read() {
    let text = b"cpu  100 20 30 4000 5 6 7 8 15 5\ncpu0 1 2 3 4\ncpu1 1 2 3 4\nintr 5\n";
    let cpu = cpu(text, true).unwrap();
    assert_eq!((cpu.user, cpu.system, cpu.guest), (100, 30, 20));
    assert_eq!(super::cpu(text, false).unwrap().user, 120);
    assert_eq!(processors(text), 2);
    // Linux before 2.6.24 has no guests
    assert_eq!(
        super::cpu(b"cpu  100 20 30 4000 5 6 7 8\n", true)
            .unwrap()
            .user,
        120
    );
}

#[test]
fn the_memory_of_the_system_is_read() {
    assert_eq!(
        total_memory(b"MemTotal:       16 kB\nMemFree: 1 kB\n"),
        Some(16384)
    );
    assert_eq!(total_memory(b""), None);
}

#[test]
fn ids_in_namespaces() {
    let text = b"Name:\tjava\nPid:\t812\nNSpid:\t812\t30\t1\nThreads:\t4\n";
    assert_eq!(namespace_ids(text), [812, 30, 1]);
    assert!(namespace_ids(b"Name:\tjava\nPid:\t812\n").is_empty());
}

/// A file that an old system showed, from `tests/fixtures`.
macro_rules! recorded {
    ($name:literal) => {
        include_bytes!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/fixtures/",
            $name
        ))
    };
}

/// CentOS 7 with Linux 3.10: a service that runs as a user of its own.
#[test]
fn files_of_linux_3_10() {
    let stat = stat(recorded!("centos7/stat"), true).unwrap();
    assert_eq!(*stat.command, *b"chronyd");
    assert_eq!((stat.parent, stat.started), (1, 1576));
    assert_eq!((stat.own.cpu.system, stat.own.faults.major), (4, 2));
    let text = recorded!("centos7/status");
    let status = status(text).unwrap();
    assert_eq!((status.user, status.user_group), (998, 995));
    assert_eq!(status.memory.resident, 1708 * 1024);
    assert_eq!(status.memory.shared, 1284 * 1024);
    assert_eq!(status.switches.voluntary, 100);
    assert!(namespace_ids(text).is_empty());
    let io = io(recorded!("centos7/io"));
    assert_eq!((io.logical_read, io.physical_read), (18916, 139_264));
    let limits = recorded!("centos7/limits");
    assert_eq!(open_files_limit(limits), Some(1024));
    let cgroup = cgroup(recorded!("centos7/cgroup"));
    assert_eq!(cgroup, Some(&b"/system.slice/chronyd.service"[..]));
}

/// Ubuntu 18.04 with Linux 4.15: the first process, with both versions of cgroups.
#[test]
fn files_of_linux_4_15() {
    let stat = stat(recorded!("ubuntu1804/stat"), true).unwrap();
    assert_eq!((stat.parent, stat.started), (0, 10));
    assert_eq!(
        (stat.children.cpu.user, stat.children.cpu.system),
        (1787, 1684)
    );
    let text = recorded!("ubuntu1804/status");
    assert_eq!(status(text).unwrap().memory.shared, 6680 * 1024);
    assert_eq!(namespace_ids(text), [1]);
    let limits = recorded!("ubuntu1804/limits");
    assert_eq!(open_files_limit(limits), Some(1_048_576));
    let cgroup = cgroup(recorded!("ubuntu1804/cgroup"));
    assert_eq!(cgroup, Some(&b"/init.scope"[..]));
}
