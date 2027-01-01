// SPDX-License-Identifier: GPL-3.0-or-later
//! How a collector is written, wherever it runs: charts as tables, devices that come and go, files, options and ticks.
//!
//! A module does not know where its samples go: it gives them to a [`Sink`].
//!
//! | You write | Begin at | Its samples go to |
//! |---|---|---|
//! | a program of its own, such as `perf.plugin` | the head of the crate `nd-plugin`, which has all of this too | the daemon, through stdout |
//! | a collector inside of the daemon | here, then the head of the crate `nd-collect` | the data model |
//!
//! This crate knows neither the daemon nor the protocol of plugins. What only Linux has is in [`linux`]. [`Helper`],
//! [`page_size`] and [`Stop::fd`] exist only on Unix. The performance counters of Windows are in [`perf`].
//!
//! # How to write a module
//!
//! A module is a struct with a sample, a static table of charts over it, a function that starts it, and `collect`:
//!
//! ```
//! use nd_collect_framework::*;
//!
//! pub const MODULE: ModuleDef = ModuleDef::new("pools.plugin", "pools", Start::Module(start));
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
//! - **Dimensions known only at runtime**: [`Env::dynamic`] and [`dyn_dim`]. Factors that differ between instances: [`Factor::Of`].
//! - **Files.** [`KeptFile`] for what is read each time, [`Attribute`] for one value of `/sys`, [`Keys`] for names with
//!   numbers, `linux::mountinfo`. `collect` returns errors with `?` and is called again; [`Failure::Disable`] ends the module,
//!   and [`Failure::End`] the program, for one of the reasons of [`Ending`].
//! - **Options.** Read all of them in `start`, also those of charts that do not exist here. Read options of a device with
//!   `env.options().device(name)`, and `only_if_set()` where there may be many.
//! - **Slower work**: [`Module::every`], `min_every` of a chart, or [`Every`]. **What may block** (mounts, helpers,
//!   servers) goes to a `thread` of its own, [`Start::Loop`] or [`Env::spawn`]; for programs use [`Helper`].
//! - **What modules tell each other**, and Functions, is in [`Env::shared`], a type of your own: `Env<Known>`,
//!   `ModuleDef<Known>`. Without it, it is `()`.
//! - **A loop of its own** ([`Start::Loop`]) is for a module that cannot be called at ticks: it reads the lines of a program
//!   as they come (`tc`), or its sleep is what it measures (`idlejitter`). A thread of its own alone does not need it, only
//!   another [`ModuleDef::thread`]. The loop returns when [`Worker::next`] says None or the [`Stop`] is set, and does its work
//!   in [`Worker::work`], so that it is counted and sent. [`Rig`] cannot run it.
//! - **Performance counters of Windows**: [`perf`] has the tables and one complete module.
//! - **Rows for a Function.** The module keeps them in what is shared, as [`Reading`]s and not as values, since another
//!   thread reads them: [`function_table`]. [`ModuleDef::on_end`] says what takes the rows away when
//!   the module ends.
//! - **Sensors of hardware** have the same Function and the same histogram on all systems: [`hw_sensors`].
//! - **Documentation.** A new chart or option goes into the `metadata.yaml` of its plugin, under `src/collectors/`.
//! - **Tests** use [`Rig`] with files in a temporary directory.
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
#[cfg(unix)]
mod child;
mod devices;
mod env;
mod file;
pub mod function_table;
pub mod hw_sensors;
mod ini;
#[cfg(target_os = "linux")]
pub mod linux;
mod options;
pub mod perf;
mod record;
mod rig;
mod schedule;
mod sink;
mod table;
#[cfg(unix)]
mod unix;
#[cfg(windows)]
mod windows;

#[cfg(unix)]
use unix as system;
#[cfg(windows)]
use windows as system;

pub use charts::{Charts, DynChart, DynDim, DynDimBuilder, DynTable, Instance, Table, dyn_dim};
#[cfg(unix)]
pub use child::{Helper, Line};
pub use devices::{Device, Devices, Scan};
pub use env::{Env, Number, Setup, host_path};
pub use file::{
    Attribute, KeptFile, Key, Keys, Separators, Words, decimal, hex, number, read_once, signed,
};
pub use ini::IniOptions;
pub use nd_base::{Algorithm, ChartType};
pub use options::{MemoryOptions, Options, Section};
pub use record::{Recorded, RecordedDimension, Recorder};
pub use rig::Rig;
pub use schedule::{
    Body, Clock, Cx, Ending, Every, Failure, JobTime, Look, Module, ModuleDef, Running, Start,
    StartLoop, StartModule, Stop, Tick, Worker, start,
};
pub use sink::{ChartSink, ChartSpec, DimensionSpec, Gone, Label, Reading, Sink, Stored};
pub use table::{ChartDef, Dim, DimBuilder, Factor, Switch, Toggle, Value, Var, dim};
#[cfg(unix)]
pub use unix::page_size;
