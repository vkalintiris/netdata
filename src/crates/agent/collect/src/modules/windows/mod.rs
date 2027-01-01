// SPDX-License-Identifier: GPL-3.0-or-later
//! The collectors of Windows. Most read performance counters: see [`nd_collect_framework::perf`].
//!
//! # How to add a module
//!
//! Take `objects.rs` as the model, with its tests; `numa.rs` for an object with instances. One file, or one folder, and one
//! line in [`ALL`]:
//!
//! - `windows_module::<YourType>("PerflibObjects")` makes the entry. The name is that of C: the option in
//!   `[plugin:windows]`, and its section is `[plugin:windows:PerflibObjects]`. The test of [`ALL`] has the names, the order
//!   and the defaults of C, so a module that C does not have needs a place there too; where the charts have another name
//!   of the module, change the entry with `ModuleDef { module: "GetSystemRam", ..windows_module::<Ram>("GetSystemRAM") }`.
//! - [`Collector`] says how it starts and how often it collects. The option `update every` is read here, for all.
//! - [`OneRow`] reads an object without instances, [`AllRows`] one with instances. A module with several objects reads them
//!   at once, with one `perf::Query` and a `perf::Reader` for each, as `network`.
//! - A role of Windows may be installed or removed while the agent runs. Decide what its charts do without the object: get
//!   a gap (return early, as `numa`) or end after a while ([`Absence`], as `iis`).
//! - Use `Env`, `ModuleDef` and [`Shared`] of this module and not those of the crate, so that it compiles for the tests on
//!   other systems.
//! - **Charts that other systems have too** are in [`crate::common`]. Contexts, dimensions and labels are those of C.
//! - **Ids.** C replaces characters in the ids of its instances, so say `Instance::new(name).sanitized()`, and where C adds
//!   a hash to the name, [`names::with_hash`]. Labels get the name as it is.
//! - **Priorities** are written into the tables. All numbers of C are in `all.h` and in `windows_plugin.h`, where an enum
//!   counts on through the modules:
//!
//! | From | Charts |
//! |---|---|
//! | 20000 | Hyper-V |
//! | 21000 | IIS, .NET, services, Active Directory, AD CS, AD FS, Exchange, MSMQ, ASP.NET, SMB, terminal services, DNS, FSRM, NPS |
//! | 25000, 25100, 25200, 25300, 25400 | IIS: sites, workers, queues of `http.sys`, cache, application pools |
//! | 25500 | printers |
//!
//! **What asks Windows itself** is only compiled there. Put what decides, calculates and describes charts into files of its
//! own, which the tests reach everywhere, and the calls with the `Collector` and the entry into `windows.rs` beside them,
//! behind `#[cfg(windows)]`; its line in [`ALL`] gets the same attribute. `power_supply` is the model; `tests::rig` starts
//! such a module with a machine that the test makes up. What may hang gets a thread: [`Env::spawn`], or another `thread` in the entry.
//!
//! # A new chart, or a wrong value
//!
//! - A counter that a chart reads is also listed in the `counters` of its [`Object`]; `counter_charts!` does both.
//! - The field `module` of a chart is the name in `windows_module`, but for `GetSystemRAM` and `PerflibServices`.
//! - In a table, `raw` with `incremental` is a counter of which the daemon makes the rate; the module then calls
//!   `restart_rates` for an instance that is new. `value` and `scaled` are already made from two reads, by
//!   [`nd_collect_framework::perf`].
//! - SQL Server is not collected here: that is the module `mssql` of `go.d.plugin`.

mod ad;
mod adcs;
mod adfs;
mod aspnet;
mod dns;
mod exchange;
mod fsrm;
mod http_queues;
mod hyperv;
mod iis;
mod memory;
mod msmq;
mod names;
mod netframework;
mod network;
mod nps;
mod numa;
mod objects;
mod pagefile;
mod power_supply;
mod printers;
mod processes;
mod processor;
#[cfg(windows)]
mod ram;
mod sensors;
mod services;
mod smb;
mod smb_client;
mod storage;
mod summed;
mod tables;
mod terminal_services;
#[cfg(test)]
mod tests;
mod thermal_zone;
mod uptime;

use std::sync::Arc;

use nd_collect_framework::perf::{Object, Perflib, Query, Reader, Row};
#[cfg(windows)]
use nd_functions::HostFunctions;

#[cfg(windows)]
use super::common::idlejitter;
use crate::{Cx, Failure, Module, NetworkInterfaces, Options};

// of this system, whichever one the crate is compiled for
pub type Env = nd_collect_framework::Env<Shared>;
pub type ModuleDef = nd_collect_framework::ModuleDef<Shared>;
#[cfg(test)]
type Rig = nd_collect_framework::Rig<Shared>;
type Setup = nd_collect_framework::Setup<Shared>;
type Start = nd_collect_framework::Start<Shared>;

/// All of them, in the order in which they run.
pub const ALL: &[ModuleDef] = &[
    uptime::MODULE,
    #[cfg(windows)]
    ram::MODULE,
    #[cfg(windows)]
    power_supply::MODULE,
    #[cfg(windows)]
    sensors::MODULE,
    #[cfg(windows)]
    services::MODULE,
    #[cfg(windows)]
    printers::MODULE,
    processes::MODULE,
    processor::MODULE,
    memory::MODULE,
    #[cfg(windows)]
    storage::DISKS,
    #[cfg(windows)]
    storage::VOLUMES,
    network::MODULE,
    #[cfg(windows)]
    smb::MODULE,
    smb_client::MODULE,
    terminal_services::MODULE,
    dns::MODULE,
    objects::MODULE,
    hyperv::MODULE,
    thermal_zone::MODULE,
    iis::MODULE,
    http_queues::MODULE,
    netframework::MODULE,
    ad::MODULE,
    adcs::MODULE,
    adfs::MODULE,
    exchange::MODULE,
    msmq::MODULE,
    numa::MODULE,
    aspnet::MODULE,
    pagefile::MODULE,
    nps::MODULE,
    #[cfg(windows)]
    fsrm::MODULE,
    #[cfg(windows)]
    idlejitter::MODULE,
];

/// The options of `[plugins]` that switch the modules which not every system has.
pub const SWITCHES: &[&str] = &["windows"];

/// How a module of this folder starts.
trait Collector {
    /// Seconds between its samples, unless the option `update every` says otherwise.
    const EVERY: u32 = 1;

    fn start(env: &Env) -> Result<Box<dyn Module>, Failure>;
}

/// A module of `windows.plugin`, on the thread they share. `name` is its option in `[plugin:windows]`, below `[plugins]
/// windows`, and its section is `[plugin:windows:NAME]`.
const fn windows_module<C: Collector>(name: &'static str) -> ModuleDef {
    ModuleDef {
        name,
        job: name,
        plugin: "windows.plugin",
        module: name,
        master_switch: Some(("plugins", "windows")),
        switch_section: "plugin:windows",
        enabled: true,
        patience: 0,
        own_section: "",
        thread: "P[windows]",
        start: Start::Module(start::<C>),
        on_end: None,
    }
}

fn start<C: Collector>(env: &Env) -> Result<Box<dyn Module>, Failure> {
    let host = env.setup.update_every;
    let every = env
        .options()
        .interval("update every", C::EVERY.max(host), host);
    let module = C::start(env)?;
    Ok(Box::new(Paced { every, module }))
}

/// A module as often as the user wants it.
struct Paced {
    every: u32,
    module: Box<dyn Module>,
}

impl Module for Paced {
    fn every(&self) -> u32 {
        self.every
    }
    fn collect(&mut self, cx: &Cx<'_>) -> Result<(), Failure> {
        self.module.collect(cx)
    }
}

/// An object with instances, such as the disks.
struct AllRows {
    query: Query,
    reader: Reader,
}

impl AllRows {
    fn new(env: &Env, object: &'static Object) -> Self {
        Self {
            query: env.shared().perflib.query(&[object]),
            reader: Reader::new(object),
        }
    }
    /// See [`Reader::read`]. None when this machine does not have the object.
    fn read(&mut self, cx: &Cx<'_>) -> Result<Option<&[Row]>, Failure> {
        let snapshot = self.query.read(cx.tick.uptime)?;
        Ok(self.reader.read(&snapshot)?)
    }
}

/// An object that has no instances, such as `Memory`.
struct OneRow(AllRows);

impl OneRow {
    fn new(env: &Env, object: &'static Object) -> Self {
        Self(AllRows::new(env, object))
    }
    /// None when this machine does not have the object.
    fn read(&mut self, cx: &Cx<'_>) -> Result<Option<&Row>, Failure> {
        Ok(self.0.read(cx)?.and_then(<[Row]>::first))
    }
}

/// For how long an object with instances is missing. A single read without it says little, but the charts of a role that
/// was removed have to end.
#[derive(Default)]
struct Absence(u32);

impl Absence {
    /// Reads in a row without the object after which nothing of it is left, as in C.
    const READS: u32 = 12;

    /// None: leave the charts as they are, so that they get a gap. Without the object for long there are no rows, and the
    /// charts end.
    fn rows<'a>(&mut self, read: Option<&'a [Row]>) -> Option<&'a [Row]> {
        if read.is_some() {
            self.0 = 0;
            return read;
        }
        self.0 = self.0.saturating_add(1);
        (self.0 >= Self::READS).then_some(&[])
    }
}

/// What the modules know together, and what one offers to another.
pub struct Shared {
    /// The performance counters.
    perflib: Arc<Perflib>,
    /// The rows of the Function `network-interfaces`.
    pub network_interfaces: NetworkInterfaces,
    /// The rows of the Function `fsrm-quotas`.
    pub fsrm_quotas: fsrm::Published,
    /// What the counters are in a test, on every system.
    #[cfg(test)]
    machine: nd_collect_framework::perf::Fake,
}

#[cfg(not(test))]
impl Default for Shared {
    fn default() -> Self {
        Self {
            perflib: Perflib::of_this_machine(),
            network_interfaces: NetworkInterfaces::of_windows(),
            fsrm_quotas: Default::default(),
        }
    }
}

#[cfg(test)]
impl Default for Shared {
    fn default() -> Self {
        let machine = nd_collect_framework::perf::Fake::default();
        // it has the names of counters from the beginning, but none of the objects
        machine.set([]);
        Self {
            perflib: Perflib::new(machine.clone()),
            network_interfaces: NetworkInterfaces::of_windows(),
            fsrm_quotas: Default::default(),
            machine,
        }
    }
}

impl Shared {
    /// `virtualization` is the label `_virtualization` of the host. Nothing here depends on it.
    #[cfg(windows)]
    pub(crate) fn of_this_host(_virtualization: String) -> Self {
        Self::default()
    }
}

/// The variables that a collector needs in the children of the daemon.
pub fn variables_of_children(_: &dyn Options) -> Vec<(String, String)> {
    Vec::new()
}

/// Registers the Functions of the modules that are not switched off.
#[cfg(windows)]
pub fn register_functions(setup: &Arc<Setup>, host: &HostFunctions, hostname: &str) {
    if network::MODULE.is_on(&*setup.options) {
        crate::register_network_interfaces(host, setup, hostname.to_owned());
    }
    fsrm::register(setup, host, hostname);
}
