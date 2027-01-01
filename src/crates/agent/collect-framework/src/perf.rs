// SPDX-License-Identifier: GPL-3.0-or-later
//! The performance counters of Windows, for collectors.
//!
//! Windows keeps *objects* of counters: `PhysicalDisk`, `Memory`, `Processor Information`. An object has either
//! *instances* (one for each disk, and often `_Total`) or one row of values. A module names the object and the counters
//! it wants, by their English names as `typeperf -qx` shows them:
//!
//! | | |
//! |---|---|
//! | [`Object`] | the description: a static with the names |
//! | [`Perflib`] | the counters of one machine, one for a program: [`Perflib::of_this_machine`] on Windows, over a [`Fake`] in tests |
//! | [`Query`] | what a module reads at each tick: all its objects at once |
//! | [`Reader`] | one object of the module; it keeps the last sample of each instance |
//! | [`Row`] | one instance (or the only row): the `S` of the chart tables |
//!
//! # A value of a row
//!
//! - [`Row::raw`]: the number as Windows counts it. Take it for what only grows (`Disk Reads/sec`, `% Idle Time` are
//!   totals in spite of their names) with `incremental` or `percent_of_incremental`, and for plain sizes with `absolute`.
//! - [`Row::value`] and [`Row::scaled`]: what Windows means by the counter, computed from this sample and the last one
//!   by the type of the counter. Take it for averages, fractions and shares of time that no algorithm of a dimension
//!   computes.
//!
//! A counter that this Windows does not have, and a value that cannot be computed, are gaps. A chart whose dimensions
//! are all gaps is not made.
//!
//! # What comes and goes
//!
//! - An **instance** that is gone is not among the rows; [`Devices::scan`](crate::Devices::scan) ends its charts.
//! - An **object** that the machine does not have (a role that is not installed, a stopped service) is `Ok(None)`.
//!   Return without touching the devices: their charts get a gap. It is looked for again at each tick, and the names are
//!   read again at most once a minute, so a role that is installed later is found without a restart.
//! - A snapshot that is **damaged** is an error: nothing is known, and the next tick tries again.
//! - An instance that **comes (back)** is [`Row::is_new`]. Say [`Charts::restart_rates`](crate::Charts::restart_rates)
//!   then, as its counters may have started again.
//!
//! Two instances may have one name (processes of one program in `.NET`). They are rows of their own, told apart by
//! [`Row::nth`]; a module whose chart is for the name adds them up.
//!
//! # A whole module
//!
//! ```
//! use std::sync::Arc;
//!
//! use nd_collect_framework::perf::{Fake, FakeObject, Object, Perflib, Query, Reader, Row};
//! use nd_collect_framework::*;
//!
//! static DISK: Object = Object {
//!     name: "PhysicalDisk",
//!     counters: &["Disk Read Bytes/sec", "Disk Write Bytes/sec", "Current Disk Queue Length"],
//! };
//!
//! static CHARTS: [ChartDef<Row>; 2] = [
//!     ChartDef {
//!         type_id: "disk", id: "{}", context: "disk.io", family: "{}",
//!         title: "Disk I/O Bandwidth", units: "KiB/s", priority: 2000,
//!         dims: &[
//!             dim("reads").scale(1, 1024).incremental(|d: &Row| d.raw("Disk Read Bytes/sec")),
//!             dim("writes").scale(-1, 1024).incremental(|d: &Row| d.raw("Disk Write Bytes/sec")),
//!         ],
//!         ..ChartDef::AREA
//!     },
//!     ChartDef {
//!         type_id: "disk_qops", id: "{}", context: "disk.qops", family: "{}",
//!         title: "Disk Current I/O Operations", units: "operations", priority: 2001,
//!         dims: &[dim("operations").absolute(|d: &Row| d.raw("Current Disk Queue Length"))],
//!         ..ChartDef::LINE
//!     },
//! ];
//!
//! struct Disks { query: Query, disk: Reader, table: Table<Row>, disks: Devices<String, Charts<Row>> }
//!
//! impl Disks {
//!     fn new(env: &Env, perflib: &Arc<Perflib>) -> Self {
//!         Self {
//!             query: perflib.query(&[&DISK]),
//!             disk: Reader::new(&DISK),
//!             table: env.table(&CHARTS),
//!             disks: Devices::default(),
//!         }
//!     }
//! }
//!
//! impl Module for Disks {
//!     fn collect(&mut self, cx: &Cx<'_>) -> Result<(), Failure> {
//!         let Self { query, disk, table, disks } = self;
//!         let snapshot = query.read(cx.tick.uptime)?;
//!         // without the object the charts stay and get a gap
//!         let Some(rows) = disk.read(&snapshot)? else { return Ok(()) };
//!         disks.scan(|disks| {
//!             for row in rows.iter().filter(|row| !row.is_total()) {
//!                 let new = || table.charts(Instance::new(row.name()).label("device", row.name()));
//!                 let charts = disks.visit(row.name(), new);
//!                 if row.is_new() {
//!                     charts.restart_rates();
//!                 }
//!                 charts.update(cx, row);
//!             }
//!             Ok(())
//!         })
//!     }
//! }
//!
//! // In the program, `start` is `Disks::new(env, &env.shared().perflib)`. A test gives it a machine that it made up:
//! const MODULE: ModuleDef = ModuleDef::new("windows.plugin", "PerflibStorage", Start::Module(|_| {
//!     Err(Failure::disable("only in the test"))
//! }));
//!
//! let machine = Fake::default();
//! let disk = |reads| {
//!     FakeObject::new("PhysicalDisk")
//!         .counters(DISK.counters)
//!         .instance("0 C:", &[reads, 20, 1])
//!         .instance("_Total", &[reads, 20, 1])
//! };
//! machine.set([disk(1024)]);
//! let perflib = Perflib::new(machine.clone());
//! let mut rig = Rig::start_with(&MODULE, std::path::Path::new(""), [], |env| {
//!     Ok(Box::new(Disks::new(env, &perflib)))
//! })?;
//! rig.collect()?;
//! machine.set([disk(3072)]);
//! rig.after(1)?;
//! assert_eq!(rig.recorder.live(), ["disk.0 C:", "disk_qops.0 C:"]);
//! assert_eq!(rig.recorder.chart("disk.0 C:").unwrap().value("reads"), Some(3072));
//! # Ok::<(), Failure>(())
//! ```

mod fake;
mod query;
mod reader;

pub use fake::{Fake, FakeObject};
pub use nd_perfdata::CounterType;
pub use query::{Perflib, Query, Snapshot, Source};
pub use reader::{Object, Reader, Row};
