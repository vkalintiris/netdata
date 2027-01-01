// SPDX-License-Identifier: GPL-3.0-or-later
//! The built-in collectors of the daemon.
//!
//! How a module is written is in the head of [`nd_collect_framework`], and all of that crate is here too. This crate has the
//! [`modules`], what they share ([`Shared`]), their Functions ([`modules::register_functions`]) and the way of samples into
//! the data model ([`HostSink`]).
//!
//! # How to add a module
//!
//! ```ignore
//! use super::proc_module; // `freebsd_module` for FreeBSD, `macos_module` for macOS
//! use crate::{Env, Failure, Module, ModuleDef, Start};
//!
//! // the name of the switch in `[plugin:proc]` and of its section, and the name in the charts of the daemon about itself
//! pub(super) const MODULE: ModuleDef = proc_module("/proc/pools", "pools", Start::Module(start));
//!
//! fn start(env: &Env) -> Result<Box<dyn Module>, Failure> {
//!     let path = env.path("filename to monitor", "/proc/pools");
//!     // see the head of nd-collect-framework
//! }
//! ```
//!
//! - Put it into the folder of its system in [`modules`], or into `common`, and into the list `ALL` of each such system, at
//!   its place in the order of C. Its options have the names and defaults of C, and are only set where C asks whether they
//!   exist: [`Section::only_if_set`].
//!   For Windows see the head of `modules/windows/mod.rs`: its modules are written and tested on any system.
//! - **Charts that others make too** are in [`common`].
//! - **Rows for a Function** are in [`Shared`]; their registration is in [`modules::register_functions`].
//! - `tools/compare_charts.py` compares with the C daemon.

#![forbid(unsafe_code)]

pub mod common;
mod model;
pub mod modules;
mod network_interfaces;
mod shared;
#[cfg(unix)]
mod sys;

pub use model::HostSink;
pub use modules::Shared;
pub use nd_collect_framework::{
    Attribute, Body, ChartDef, ChartSink, ChartSpec, Charts, Clock, Cx, Device, Devices, Dim,
    DimBuilder, DimensionSpec, DynChart, DynDim, DynTable, Every, Factor, Failure, Gone,
    IniOptions, Instance, JobTime, KeptFile, Key, Keys, Label, MemoryOptions, Module, Number,
    Options, Reading, Recorded, RecordedDimension, Recorder, Scan, Section, Separators, Sink, Stop,
    Stored, Switch, Table, Tick, Toggle, Value, Var, Words, Worker, decimal, dim, dyn_dim,
    function_table, hex, hw_sensors, number, read_once, signed, start,
};
#[cfg(unix)]
pub use nd_collect_framework::{Helper, Line};
pub use network_interfaces::{NetworkInterfaces, register_network_interfaces};
pub use shared::setup;

/// The types of the framework, for modules that share [`Shared`].
pub type Env = nd_collect_framework::Env<Shared>;
pub type ModuleDef = nd_collect_framework::ModuleDef<Shared>;
pub type Rig = nd_collect_framework::Rig<Shared>;
pub type Running = nd_collect_framework::Running<Shared>;
pub type Setup = nd_collect_framework::Setup<Shared>;
pub type Start = nd_collect_framework::Start<Shared>;
