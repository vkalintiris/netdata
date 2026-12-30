// SPDX-License-Identifier: GPL-3.0-or-later
//! The shared layer of the built-in collectors: charts as tables, devices that come and go, files and options.
//!
//! # How to write a module
//!
//! A module is a struct with a sample, a static table of charts over it, a function that starts it, and `collect`:
//!
//! ```
//! use nd_collect::*;
//!
//! pub const MODULE: ModuleDef = ModuleDef::proc("/proc/pools", "pools", Start::Module(start));
//!
//! struct Pool { read: u64, faults: Option<u64> }
//!
//! static CHARTS: [ChartDef<Pool>; 1] = [ChartDef {
//!     type_id: "pool", id: "{}", context: "pool.io", family: "{}",
//!     title: "Pool I/O", units: "KiB/s", priority: 2900,
//!     switch: Switch::OnDemand("bandwidth for all pools", Toggle::Auto),
//!     when: Some(|p| p.read > 0),
//!     dims: &[
//!         dim("reads").scale(1, 1024).incremental(|p| p.read.into()),
//!         dim("faults").incremental(|p| Value::or_absent(p.faults)),
//!     ],
//!     ..ChartDef::AREA
//! }];
//!
//! struct Pools { file: KeptFile, table: Table<Pool>, pools: Devices<String, Charts<Pool>> }
//!
//! fn start(env: &Env) -> Result<Box<dyn Module>, Failure> {
//!     let path = env.path("filename to monitor", "/proc/pools");
//!     Ok(Box::new(Pools { table: env.table(&CHARTS), file: KeptFile::open(path)?, pools: Devices::default() }))
//! }
//!
//! impl Module for Pools {
//!     fn collect(&mut self, cx: &Cx<'_>) -> Result<(), Failure> {
//!         let Self { file, table, pools } = self;
//!         pools.scan(|pools| {
//!             for line in file.read()?.lines() {
//!                 let Some([name, read]) = Separators::SPACE.first(line) else { continue };
//!                 let new = || table.charts(Instance::new(name).label("device", name));
//!                 pools.visit(name, new).update(cx, &Pool { read: number(read), faults: None });
//!             }
//!             Ok(())
//!         })
//!     }
//! }
//! ```
//!
//! - **Values.** `Value::Absent`: this system does not have the dimension, so it is not made. `Value::Gap`: no sample now. A
//!   chart without any value is not updated. An option that is `yes` overrides `when`; `no` makes no chart.
//! - **Dimensions known only at runtime**: [`Env::dynamic`]. Factors that differ between instances: [`Factor::Of`].
//! - **Files.** [`KeptFile`] for what is read each time, [`Attribute`] for one value of `/sys`, [`Keys`] for names with
//!   numbers, [`mountinfo`]. `collect` returns errors with `?` and is called again; [`Failure::Disable`] ends the module.
//! - **Options.** Read all of them in `start`, also those of charts that do not exist here, with the names and defaults of
//!   C. Read options of a device with `env.options().device(name)`, and `only_if_set()` where C asks whether they exist.
//! - **Slower work**: [`Module::every`], `min_every` of a chart, or [`Every`]. **What may block** (mounts, helpers,
//!   servers) goes to a `thread` of its own, [`Start::Loop`] or [`Env::spawn`]; for programs use [`Helper`].
//! - **Charts that others make too** are in [`common`]. What modules tell each other is in [`Shared`].
//! - **A loop of its own** ([`Start::Loop`]) is for a module that cannot be called at ticks: it reads the lines of a program
//!   as they come (`tc`), or its sleep is what it measures (`idlejitter`). A thread of its own alone does not need it, only
//!   another [`ModuleDef::thread`]. The loop returns when [`Worker::next`] says None or the [`Stop`] is set, and does its work
//!   in [`Worker::work`], so that it is counted. [`Rig`] cannot run it.
//! - **Rows for a Function.** The module keeps them in [`Shared`], as [`Reading`]s and not as values, since another thread
//!   reads them. The table and its registration are in [`functions`]. The module starts with
//!   [`Start::ModuleWithRows`] or [`Start::LoopWithRows`], which say what takes the rows away when it ends.
//! - **Documentation.** A new chart or option goes into the `metadata.yaml` of its plugin, under `src/collectors/`.
//! - **Tests** use [`Rig`] with files in a temporary directory. `tools/compare_charts.py` compares with the C daemon: run it,
//!   and add your module to [`modules::ALL`] at its place in the order of C.
//!
//! # What not to do
//!
//! - No global state, no `unwrap`, no `panic!`, no index into what the kernel wrote: use [`Separators::first`].
//! - Do not keep chart ids or look charts up. A device owns its [`Charts`]; [`Reading`] gives other threads the last value.
//! - Do not end devices yourself. [`Devices::scan`] does it, but not after an error: return the error from the closure.
//! - Do not skip `visit` for a device that has nothing to show: it would be gone. Skip its `update`.
//! - Do not calculate rates or percentages of counters: the algorithm of the dimension does. When the source of counters is
//!   replaced, call [`Charts::restart_rates`].
//! - Do not sanitize names or cut them: the sink does. It keeps ids as they are. Do not add labels `_collect_*`.
//! - Do not write a path without [`Env::host_path`] or [`Env::path`]: the host may be under a prefix.
//! - Do not copy what C does with words: here a line that ends in a separator has no empty last word.

#![forbid(unsafe_code)]

mod charts;
mod child;
pub mod common;
mod devices;
mod env;
mod file;
pub mod functions;
mod interfaces;
mod model;
pub mod modules;
pub mod mountinfo;
mod network_interfaces;
mod options;
mod record;
mod rig;
mod schedule;
mod sink;
mod sys;
mod table;

pub use charts::{Charts, DynChart, DynDim, DynTable, Instance, Table};
pub use child::{Helper, Line};
pub use devices::{Device, Devices, Scan};
pub use env::{Env, Number, Setup, Shared};
pub use file::{
    Attribute, KeptFile, Key, Keys, Separators, Words, decimal, hex, number, read_once, signed,
};
pub use interfaces::{ContainerInterface, Interfaces};
pub use model::HostSink;
pub use network_interfaces::{NetworkInterfaces, register_network_interfaces};
pub use options::{MemoryOptions, Options, Section};
pub use record::{Recorded, RecordedDimension, Recorder};
pub use rig::Rig;
pub use schedule::{
    Body, Clock, Cx, Every, Failure, JobTime, Module, ModuleDef, Running, Start, StartLoop,
    StartModule, Stop, Tick, Worker, start,
};
pub use sink::{ChartSink, ChartSpec, DimensionSpec, Gone, Label, Reading, Sink, Stored};
pub use table::{ChartDef, Dim, DimBuilder, Factor, Switch, Toggle, Value, Var, dim};
