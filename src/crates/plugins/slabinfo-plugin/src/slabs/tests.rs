// SPDX-License-Identifier: GPL-3.0-or-later
use std::{fs, path::Path};

use nd_plugin::{Algorithm, ChartType, PluginSink, Rig};
use nd_plugin_test::TestDaemon;
use tempfile::TempDir;

use super::*;

const HEAD: &str = "\
slabinfo - version: 2.1
# name            <active_objs> <num_objs> <objsize> <objperslab> <pagesperslab> : tunables <limit> <batchcount> <sharedfactor> : slabdata <active_slabs> <num_slabs> <sharedavail>
";
const DENTRY: &str = "\
dentry            227361 235158    192   42    2 : tunables    0    0    0 : slabdata   5599   5599      0
";
/// Nothing in use, and no objects.
const EMPTY: &str = "\
fuse(abc)              0      0    128   32    1 : tunables    0    0    0 : slabdata      0      0      0
";
/// Of a kernel with CONFIG_DEBUG_SLAB.
const STATISTICS: &str = "\
size-64             1000   1062     64   59    1 : tunables  120   60    8 : slabdata     18     18      0 : globalstat    1062   1062    18    0    0    0   91    0    0 : cpustat    982     18      0      0
";

fn host(text: &str) -> TempDir {
    let dir = tempfile::tempdir().unwrap();
    fs::create_dir(dir.path().join("proc")).unwrap();
    write(dir.path(), text);
    dir
}

fn write(host: &Path, text: &str) {
    fs::write(host.join("proc/slabinfo"), text).unwrap();
}

fn rig(host: &TempDir) -> Rig {
    Rig::start(&MODULE, host.path(), []).unwrap()
}

#[test]
fn each_cache_is_a_dimension() {
    let host = host(&format!("{HEAD}{DENTRY}{EMPTY}{STATISTICS}broken 1 2 3\n"));
    let mut rig = rig(&host);
    rig.collect().unwrap();
    let page = i64::try_from(page_size()).unwrap();

    let memory = rig.recorder.chart("mem.slabmemory").unwrap();
    assert_eq!((&*memory.title, &*memory.units), ("Memory Usage", "B"));
    assert_eq!((&*memory.family, memory.priority), ("slab", 3000));
    assert_eq!((&*memory.plugin, &*memory.module), ("slabinfo.plugin", ""));
    assert_eq!(memory.kind, ChartType::Line);
    assert_eq!(memory.context, "mem.slabmemory");
    let names: Vec<_> = memory.dimensions.iter().map(|one| &*one.id).collect();
    assert_eq!(names, ["dentry", "fuse(abc)", "size-64"]);
    let dentry = memory.dimension("dentry").unwrap();
    assert_eq!(dentry.algorithm, Algorithm::Absolute);
    assert_eq!((dentry.multiplier, dentry.divisor), (1, 1));
    assert_eq!(dentry.value, Some(5599 * 2 * page));
    assert_eq!(memory.value("size-64"), Some(18 * page));

    let filling = rig.recorder.chart("mem.slabfilling").unwrap();
    assert_eq!(filling.title, "Object Filling");
    assert_eq!((&*filling.units, filling.priority), ("%", 3001));
    assert_eq!(filling.value("dentry"), Some(96));
    assert_eq!(filling.value("fuse(abc)"), Some(0));

    let waste = rig.recorder.chart("mem.slabwaste").unwrap();
    assert_eq!((&*waste.title, waste.priority), ("Memory waste", 3002));
    let used = 227_361 * 192;
    assert_eq!(waste.value("dentry"), Some(5599 * 2 * page - used));
}

#[test]
fn a_cache_that_is_gone_ends() {
    let host = host(&format!("{HEAD}{DENTRY}{STATISTICS}"));
    let mut rig = rig(&host);
    rig.collect().unwrap();
    write(host.path(), &format!("{HEAD}{STATISTICS}"));
    rig.collect().unwrap();
    for id in ["mem.slabmemory", "mem.slabfilling", "mem.slabwaste"] {
        let chart = rig.recorder.chart(id).unwrap();
        assert_eq!(chart.dimensions.len(), 1, "{id}");
        assert!(chart.dimension("size-64").is_some());
    }
}

#[test]
fn large_and_odd_numbers() {
    let separators = Separators::new(":");
    let parse = |line| Slab::parse(line, &separators, 4096);
    // more than 4 GiB
    let line = "a 1 1 64 32 8 : tunables 0 0 0 : slabdata 1048576 1048576 0";
    assert_eq!(parse(line).unwrap().memory, 32 << 30);
    // more objects in use than there is room, for a moment
    let line = "a 100 90 4096 1 1 : tunables 0 0 0 : slabdata 90 90 0";
    let slab = parse(line).unwrap();
    assert_eq!((slab.waste, slab.filling), (0, 111));
    assert!(HEAD.lines().all(|line| parse(line).is_none()));
}

#[test]
fn without_the_file_there_is_nothing_to_do() {
    let host = tempfile::tempdir().unwrap();
    assert!(Rig::start(&MODULE, host.path(), []).is_err());
}

#[test]
fn the_daemon_takes_it() {
    let host = host(&format!("{HEAD}{DENTRY}{EMPTY}"));
    let daemon = TestDaemon::new();
    let mut rig = rig(&host).with_sink(PluginSink::to(daemon.clone()));
    rig.collect().unwrap();
    write(host.path(), &format!("{HEAD}{DENTRY}"));
    rig.after(1).unwrap();
    let charts = ["mem.slabfilling", "mem.slabmemory", "mem.slabwaste"];
    assert_eq!(daemon.charts(), charts);
    assert_eq!(daemon.collections(), 6);
}
