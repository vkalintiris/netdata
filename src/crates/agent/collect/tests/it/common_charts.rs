// SPDX-License-Identifier: GPL-3.0-or-later
//! The charts that every operating system has.

use std::sync::Arc;

use nd_collect::{
    ChartDef, Cx, Env, Failure, Instance, MemoryOptions, ModuleDef, Recorder, Setup, Start, Tick,
    common,
};

#[test]
fn charts_of_every_system_have_their_ids_and_plugins() {
    const MODULE: ModuleDef = ModuleDef::new(
        "test.plugin",
        "test",
        Start::Module(|_| Err(Failure::disable("not used"))),
    );
    fn make<S: Default>((env, recorder): &(Env, Arc<Recorder>), defs: &'static [ChartDef<S>]) {
        let cx = Cx {
            sink: &**recorder,
            tick: Tick::read(1),
        };
        let mut charts = env.table(defs).charts(Instance::new("x"));
        charts.update(&cx, &S::default());
    }
    let env = Setup::bare(MemoryOptions::new([]), "".into(), 1).env(&MODULE);
    let bench = (env, Recorder::new());
    make(&bench, &common::DISK);
    make(&bench, &common::SYSTEM_IO);
    make(&bench, &common::MEMORY);
    make(&bench, &common::SWAP);
    make(&bench, &common::PAGE_FAULTS);
    make(&bench, &common::PROCESSES);
    make(&bench, &common::SEMAPHORES);
    let charts = bench.1.charts();
    let expected = [
        "disk.x",
        "disk_ops.x",
        "disk_qops.x",
        "disk_busy.x",
        "disk_util.x",
        "disk_iotime.x",
        // await, avgsz, svctm and mem.available are not there without their values
        "system.io",
        "system.ram",
        "mem.swap",
        "mem.pgfaults",
        "system.intr",
        "system.ctxt",
        "system.processes",
        "system.ipc_semaphores",
    ];
    assert_eq!(charts.keys().collect::<Vec<_>>(), expected);
    assert_eq!(charts["disk.x"].plugin, "proc");
    assert_eq!(charts["system.ram"].plugin, "test.plugin");
}
