// SPDX-License-Identifier: GPL-3.0-or-later
//! The collector over trees of files. The expected values are those of the C daemon over the same files.

use std::{fs, sync::Arc, time::Duration};

use tempfile::TempDir;

use super::{Discovery, MODULE, collector::Collector};
use crate::{Cx, MemoryOptions, Recorder, Setup, Tick};

const MIB: u64 = 1 << 20;

/// A host with one tree of cgroups, and the collector of it.
struct Fixture {
    root: TempDir,
    recorder: Arc<Recorder>,
    discovery: Discovery,
    collector: Collector,
    setup: Arc<Setup>,
    second: u64,
}

impl Fixture {
    fn new(unified: bool, files: &[(&str, &str)]) -> Self {
        let root = tempfile::tempdir().unwrap();
        write(&root, "proc/meminfo", "MemTotal: 16000000 kB\n");
        for (path, text) in files {
            write(&root, &format!("sys/fs/cgroup/{path}"), text);
        }
        let options = MemoryOptions::new([(
            "plugin:cgroups",
            "use unified cgroups",
            if unified { "yes" } else { "no" },
        )]);
        let setup = Setup::bare(options, root.path().into(), 1);
        let env = setup.env(&MODULE);
        let mut discovery = Discovery::new(&env, false);
        discovery.scan();
        let collector = Collector::new(&env, Vec::new());
        Self {
            root,
            recorder: Recorder::new(),
            discovery,
            collector,
            setup,
            second: 0,
        }
    }

    fn write(&self, path: &str, text: &str) {
        write(&self.root, &format!("sys/fs/cgroup/{path}"), text);
    }
    fn remove(&self, path: &str) {
        let path = self.root.path().join("sys/fs/cgroup").join(path);
        if path.is_dir() {
            fs::remove_dir_all(path).unwrap();
        } else {
            fs::remove_file(path).unwrap();
        }
    }

    /// One update, a second after the last one.
    fn collect(&mut self) {
        self.second += 1;
        let cx = Cx {
            sink: &*self.recorder,
            tick: Tick {
                now: 1_700_000_000_000_000 + self.second * 1_000_000,
                uptime: Duration::from_secs(1000 + self.second),
                elapsed: Duration::from_secs(u64::from(self.second > 1)),
                update_every: 1,
            },
        };
        self.collector.collect(&cx);
    }

    /// The rows of the Function of containers.
    fn rows(&self) -> usize {
        let table = crate::modules::linux::functions::cgroups_table(&self.setup, false, "host", 0);
        let table: serde_json::Value = serde_json::from_slice(&table).unwrap();
        table["data"].as_array().unwrap().len()
    }

    /// The values of the last update of the chart whose id ends like this, in the order of its dimensions.
    fn values(&self, cgroup: &str, chart: &str) -> Vec<Option<i64>> {
        let chart = self.chart(cgroup, chart).unwrap();
        chart.dimensions.iter().map(|d| d.value).collect()
    }
    fn chart(&self, cgroup: &str, chart: &str) -> Option<crate::Recorded> {
        let suffix = format!("{cgroup}.{chart}");
        let charts = self.recorder.charts();
        let found = charts
            .into_iter()
            .find(|(id, c)| !c.obsolete && id.ends_with(&suffix));
        found.map(|(_, chart)| chart)
    }
}

fn write(root: &TempDir, path: &str, text: &str) {
    let path = root.path().join(path);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}

fn all(values: &[i64]) -> Vec<Option<i64>> {
    values.iter().copied().map(Some).collect()
}

fn unified_cgroup(id: &str) -> Vec<(String, String)> {
    let memory = format!(
        "anon {}\nfile {}\nkernel_stack 1\nslab 2\nsock 3\nanon_thp 4\npgfault 1000\npgmajfault 10\n\
         inactive_file {}\n",
        100 * MIB,
        50 * MIB,
        20 * MIB
    );
    let pressure = "some avg10=1.50 avg60=2.25 avg300=3.00 total=4000000\n\
                    full avg10=0.50 avg60=0.00 avg300=0.00 total=2000000\n";
    [
        ("cpu.stat", "user_usec 6000000\nsystem_usec 3000000\nnr_periods 100\nnr_throttled 10\nthrottled_usec 7000\n".into()),
        ("cpu.max", "50000 100000\n".into()),
        ("cpu.weight", "100\n".into()),
        ("memory.current", format!("{}\n", 200 * MIB)),
        ("memory.swap.current", format!("{}\n", 10 * MIB)),
        ("memory.max", format!("{}\n", 512 * MIB)),
        ("memory.stat", memory),
        ("io.stat", "8:0 rbytes=100 wbytes=200 rios=3 wios=4\n254:0 rbytes=10 wbytes=20 rios=1 wios=1\n".into()),
        ("pids.current", "7\n".into()),
        ("cpu.pressure", pressure.into()),
        ("io.pressure", pressure.into()),
        ("cgroup.procs", String::new()),
    ]
    .into_iter()
    .map(|(name, text): (&str, String)| (format!("{id}/{name}"), text))
    .collect()
}

fn fixture(unified: bool, cgroups: &[&str]) -> Fixture {
    let files: Vec<_> = cgroups.iter().flat_map(|id| unified_cgroup(id)).collect();
    let files: Vec<_> = files.iter().map(|(p, t)| (&**p, &**t)).collect();
    Fixture::new(unified, &files)
}

#[test]
fn a_container_of_the_unified_hierarchy() {
    let mut f = fixture(true, &["docker/web"]);
    // the share of the limit needs the variable first, and then a value to compare with
    f.collect();
    f.collect();
    f.write(
        "docker/web/cpu.stat",
        "user_usec 6200000\nsystem_usec 3100000\nnr_periods 110\nnr_throttled 14\nthrottled_usec 37000\n",
    );
    f.collect();
    assert_eq!(f.values("web", "cpu"), all(&[6_200_000, 3_100_000]));
    assert_eq!(f.values("web", "throttled"), all(&[40]));
    // 30% of a core out of the half that it may use.
    let used = f.chart("web", "cpu_limit").unwrap();
    assert_eq!(used.dimensions[0].value, Some(60_000_000));
    assert_eq!(f.values("web", "io"), all(&[110, 220]));
    assert_eq!(f.values("web", "serviced_ops"), all(&[4, 5]));
    let ram = i64::try_from(180 * MIB).unwrap();
    assert_eq!(f.values("web", "mem_usage")[0], Some(ram));
    assert_eq!(
        f.values("web", "mem_usage")[1],
        Some(i64::try_from(10 * MIB).unwrap())
    );
    assert_eq!(f.values("web", "pids_current"), all(&[7]));
    assert_eq!(f.values("web", "cpu_some_pressure"), all(&[150, 225, 300]));
    assert_eq!(f.values("web", "io_full_pressure_stall_time"), all(&[2000]));
}

#[test]
fn a_service_has_its_memory_and_no_limits() {
    let mut f = fixture(true, &["system.slice/ssh.service"]);
    f.collect();
    let memory = f.chart("ssh", "mem_usage").unwrap();
    assert_eq!(memory.context, "systemd.service.memory.usage");
    assert!(f.chart("ssh", "cpu_limit").is_none());
    assert!(f.chart("ssh", "mem_usage_limit").is_none());
}

#[test]
fn a_cgroup_that_is_gone_takes_its_charts_and_its_row() {
    let mut f = fixture(true, &["docker/web", "docker/db"]);
    f.collect();
    assert_eq!(f.rows(), 2);
    f.remove("docker/db");
    f.discovery.scan();
    f.collect();
    assert!(f.chart("db", "cpu").is_none());
    assert!(f.chart("web", "cpu").is_some());
    assert_eq!(f.rows(), 1);
}

#[test]
fn the_time_for_a_name_fits_in_32_bits() {
    let given = [-1, 0, 120, 2_147_483, 2_147_484, i64::MAX];
    let expected = [0, 0, 120_000, 2_147_483_000, 2_147_483_647, 2_147_483_647];
    assert_eq!(given.map(super::config::name_timeout_ms), expected);
}

#[test]
fn a_service_that_restarts_keeps_its_charts() {
    let id = "system.slice/ssh.service";
    let mut f = fixture(true, &[id]);
    f.collect();
    let cgroups = f.setup.clone();
    let cgroups = &cgroups.shared.cgroups;
    let instance =
        |of: &crate::modules::linux::cgroups::Registry| of.snapshot().cgroups[0].instance;
    let before = instance(cgroups);
    // the update falls into the moment without a cgroup: a scan now would forget the service
    f.remove(id);
    f.collect();
    assert!(!cgroups.take_read_error());
    for (path, text) in unified_cgroup(id) {
        f.write(&path, &text);
    }
    f.collect();
    assert!(cgroups.take_read_error());
    f.discovery.scan();
    f.collect();
    assert_eq!(instance(cgroups), before);
    assert_eq!(f.values("ssh", "pids_current"), all(&[7]));
    assert!(!cgroups.take_read_error());
}

#[test]
fn without_a_limit_the_host_is_the_limit_and_without_the_file_there_is_none() {
    let mut f = fixture(true, &["docker/web"]);
    f.write("docker/web/memory.max", "max\n");
    f.collect();
    f.collect();
    // 180 MiB of the 16000000 kB of the host are 1.15 percent.
    assert_eq!(f.values("web", "mem_utilization"), all(&[1]));
    f.remove("docker/web/memory.max");
    f.collect();
    assert!(f.chart("web", "mem_utilization").is_none());
    assert!(f.chart("web", "mem_usage_limit").is_none());
}

#[test]
fn files_that_are_missing_or_damaged_leave_the_rest() {
    let mut f = fixture(true, &["docker/web"]);
    f.remove("docker/web/io.stat");
    f.write("docker/web/memory.current", "abc\n");
    f.write("docker/web/pids.current", "\n");
    f.collect();
    assert!(f.chart("web", "io").is_none());
    assert!(f.chart("web", "cpu").is_some());
}

#[test]
fn a_container_of_the_legacy_hierarchies() {
    let files = [
        ("cpuacct/docker/web/cpuacct.stat", "user 600\nsystem 300\n"),
        ("cpuacct/docker/web/cgroup.procs", ""),
        ("memory/docker/web/memory.usage_in_bytes", "209715200\n"),
        (
            "memory/docker/web/memory.memsw.usage_in_bytes",
            "220200960\n",
        ),
        (
            "memory/docker/web/memory.stat",
            "total_inactive_file 20971520\n",
        ),
        ("memory/docker/web/memory.failcnt", "3\n"),
        ("memory/docker/web/cgroup.procs", ""),
        (
            "blkio/docker/web/blkio.io_merged_recursive",
            "8:0 Read 2048\n8:0 Write 4096\n",
        ),
        ("blkio/docker/web/cgroup.procs", ""),
    ];
    let mut f = Fixture::new(false, &files);
    f.collect();
    assert_eq!(f.values("web", "cpu"), all(&[600, 300]));
    assert_eq!(
        f.values("web", "mem_usage"),
        all(&[188_743_680, 10_485_760])
    );
    assert_eq!(f.values("web", "mem_failcnt"), all(&[3]));
    assert_eq!(f.values("web", "merged_ops"), all(&[2048, 4096]));
}

#[test]
fn helpers_have_the_environment_of_all_children() {
    use std::os::unix::fs::PermissionsExt;

    use super::helpers::{Context, NameAnswer, name};

    let dir = tempfile::tempdir().unwrap();
    let script = dir.path().join("cgroup-name");
    let text = "#!/bin/sh\necho \"$NETDATA_USER_CONFIG_DIR $NETDATA_HOST_PREFIX $NETDATA_CGROUP_NAME_TIMEOUT_MS\"\n";
    fs::write(&script, text).unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
    let mut setup = Setup::bare(MemoryOptions::new([]), "/host".into(), 1);
    let variables = [("NETDATA_USER_CONFIG_DIR".to_owned(), "/etc/x".into())];
    std::sync::Arc::get_mut(&mut setup)
        .unwrap()
        .child_environment = variables.into();
    let env = setup.env(&MODULE);
    let context = Context {
        env: &env,
        stop: env.stop(),
        timeout: Some(Duration::from_secs(5)),
    };
    assert_eq!(
        name(&context, &script, "/x", "x"),
        NameAnswer::Exited(Some(0), Some("/etc/x /host 5000".to_owned()))
    );
}

#[test]
fn the_counts_of_the_events_that_centos_7_leaves_at_zero_come_from_the_own_lines() {
    // memory.stat of a service on Linux 3.10
    let stat = "cache 0\nrss 1384448\npgpgin 623\npgpgout 285\npgfault 2769\npgmajfault 0\n\
                total_cache 0\ntotal_rss 1384448\ntotal_pgpgin 0\ntotal_pgpgout 0\ntotal_pgfault 0\n\
                total_pgmajfault 0\ntotal_inactive_file 0\n";
    let files = [
        ("cpuacct/docker/web/cpuacct.stat", "user 6\nsystem 3\n"),
        ("cpuacct/docker/web/cgroup.procs", ""),
        ("memory/docker/web/memory.usage_in_bytes", "2097152\n"),
        ("memory/docker/web/memory.stat", stat),
        ("memory/docker/web/cgroup.procs", ""),
    ];
    let mut f = Fixture::new(false, &files);
    f.collect();
    assert_eq!(f.values("web", "pgfaults"), all(&[2769, 0]));
    assert_eq!(f.values("web", "mem_activity"), all(&[623, 285]));
    // no lines of writeback and dirty memory, no chart
    assert!(f.chart("web", "writeback").is_none());

    // a parent without tasks of its own: the totals count
    f.write(
        "memory/docker/web/memory.stat",
        "pgpgin 0\npgfault 0\ntotal_pgpgin 700\ntotal_pgpgout 300\ntotal_pgfault 2800\ntotal_pgmajfault 1\n",
    );
    f.collect();
    assert_eq!(f.values("web", "pgfaults"), all(&[2800, 1]));
    assert_eq!(f.values("web", "mem_activity"), all(&[700, 300]));
}

#[test]
fn a_file_that_is_not_there_at_the_discovery_is_not_read() {
    // as a cgroup of Linux 7.2 below a parent without the cpu controller
    let mut files = unified_cgroup("docker/web");
    files.retain(|(path, _)| !path.ends_with("cpu.max"));
    let files: Vec<_> = files.iter().map(|(p, t)| (&**p, &**t)).collect();
    let mut f = Fixture::new(true, &files);
    // the collector looks for the files at its first update
    f.collect();
    f.write("docker/web/cpu.max", "50000 100000\n");
    f.collect();
    f.collect();
    assert!(f.chart("web", "cpu").is_some());
    assert!(f.chart("web", "cpu_limit").is_none());
}
