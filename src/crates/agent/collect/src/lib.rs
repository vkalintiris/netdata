// SPDX-License-Identifier: GPL-3.0-or-later
//! The built-in collectors of the daemon.
//!
//! How a module is written is in the head of [`nd_collect_framework`], and all of that crate is here too. This crate has the
//! [`modules`], what they share ([`Shared`]), their Functions ([`functions`]) and the way of samples into the data model
//! ([`HostSink`]).
//!
//! # How to add a module
//!
//! ```
//! use nd_collect::*;
//!
//! // the name of the switch in `[plugin:proc]` and of its section, and the name in the charts of the daemon about itself
//! pub const MODULE: ModuleDef = proc_module("/proc/pools", "pools", Start::Module(start));
//!
//! fn start(env: &Env) -> Result<Box<dyn Module>, Failure> {
//!     let path = env.path("filename to monitor", "/proc/pools");
//!     # let _ = path;
//!     Err(Failure::disable("see the head of nd-collect-framework"))
//! }
//! ```
//!
//! - Put it into [`modules::ALL`], at its place in the order of C. Its options have the names and defaults of C, and are
//!   only set where C asks whether they exist: [`Section::only_if_set`].
//! - **Charts that others make too** are in [`common`].
//! - **Rows for a Function** are in [`Shared`]; their registration is in [`functions`].
//! - `tools/compare_charts.py` compares with the C daemon.

#![forbid(unsafe_code)]

pub mod common;
pub mod functions;
mod interfaces;
mod model;
pub mod modules;
mod network_interfaces;
#[cfg(test)]
mod rows_tests;
mod shared;
mod sys;

pub use interfaces::{ContainerInterface, Interfaces};
pub use model::HostSink;
pub use nd_collect_framework::linux::mountinfo;
pub use nd_collect_framework::{
    Attribute, Body, ChartDef, ChartSink, ChartSpec, Charts, Clock, Cx, Device, Devices, Dim,
    DimBuilder, DimensionSpec, DynChart, DynDim, DynTable, Every, Factor, Failure, Gone, Helper,
    IniOptions, Instance, JobTime, KeptFile, Key, Keys, Label, Line, MemoryOptions, Module, Number,
    Options, Reading, Recorded, RecordedDimension, Recorder, Scan, Section, Separators, Sink, Stop,
    Stored, Switch, Table, Tick, Toggle, Value, Var, Words, Worker, decimal, dim, function_table,
    hex, number, read_once, signed, start,
};
pub use network_interfaces::{NetworkInterfaces, register_network_interfaces};
pub use shared::{Shared, setup};

/// The types of the framework, for modules that share [`Shared`].
pub type Env = nd_collect_framework::Env<Shared>;
pub type ModuleDef = nd_collect_framework::ModuleDef<Shared>;
pub type Rig = nd_collect_framework::Rig<Shared>;
pub type Running = nd_collect_framework::Running<Shared>;
pub type Setup = nd_collect_framework::Setup<Shared>;
pub type Start = nd_collect_framework::Start<Shared>;

/// A module of `proc.plugin`, on the thread they share. `name` is its option in `[plugin:proc]`, below `[plugins] proc`, and
/// its section is `[plugin:proc:NAME]`. `job` is its name in the charts of the daemon about itself.
pub const fn proc_module(name: &'static str, job: &'static str, start: Start) -> ModuleDef {
    ModuleDef {
        name,
        job,
        plugin: "proc.plugin",
        module: name,
        master_switch: Some(("plugins", "proc")),
        switch_section: "plugin:proc",
        enabled: true,
        patience: 0,
        own_section: "",
        thread: "P[proc]",
        start,
    }
}
