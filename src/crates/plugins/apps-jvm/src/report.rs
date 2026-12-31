// SPDX-License-Identifier: GPL-3.0-or-later
//! What goes into a collection, and what comes out of it.

use std::time::SystemTime;

use crate::charts::ChartDef;

/// A process named [`crate::COMMAND`], as apps.plugin saw it in this collection. Other names are
/// ignored.
#[derive(Clone, Copy, Debug)]
pub struct Process<'a> {
    pub pid: u32,
    pub ppid: u32,
    /// Field 22 of `/proc/PID/stat`.
    pub start_ticks: u64,
    /// The effective user. Root's JVMs are counted but not read.
    pub uid: u32,
    /// The state letter of `stat`.
    pub state: char,
    /// The kernel's name of the process, not a renamed one.
    pub command: &'a str,
    /// The cgroup path, such as `/system.slice/shop.service`; empty if unknown.
    pub cgroup: &'a str,
    /// Resident memory from the same `stat` record.
    pub rss_bytes: Option<u64>,
    /// The parent, if apps.plugin read it in this collection.
    pub parent: Option<Parent<'a>>,
    /// `/proc/PID/cmdline` as read, with its NUL separators, of the process that started at
    /// `start_ticks`; empty if unread.
    pub command_line: &'a [u8],
    /// The `NSpid` line of `/proc/PID/status`, the host's PID first; empty if unknown.
    pub namespace_pids: &'a [u32],
    pub container: Option<Container<'a>>,
}

#[derive(Clone, Copy, Debug)]
pub struct Parent<'a> {
    pub pid: u32,
    pub start_ticks: u64,
    pub command: &'a str,
    pub cgroup: &'a str,
    pub namespace_pids: &'a [u32],
}

/// What is known of the Docker container of a process; empty strings if not yet.
#[derive(Clone, Copy, Debug)]
pub struct Container<'a> {
    pub name: &'a str,
    pub image: &'a str,
}

/// One chart of this collection. Its id is [`Chart::id`], its context and the rest are in `def`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Chart {
    pub def: &'static ChartDef,
    /// The key of the JVM; `None` for the charts of the host.
    pub jvm: Option<String>,
    /// (re)define the chart, with its labels and dimensions, before the values. Set for a new
    /// chart and when a label changed.
    pub define: bool,
    /// The chart is gone: define it as obsolete. It has no values.
    pub obsolete: bool,
    pub labels: Vec<(&'static str, String)>,
    /// Dimension and value. A dimension without a measurement is not here: it gets no `SET`.
    pub values: Vec<(&'static str, u64)>,
    /// When the JVM was read: the time of the values, which is up to a collection ago. `None`
    /// for charts of the host and for charts without values.
    pub read_at: Option<SystemTime>,
}

impl Chart {
    pub fn id(&self) -> String {
        match &self.jvm {
            Some(jvm) => format!("jvm.{jvm}_{}", self.def.name),
            None => self.def.context.to_owned(),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Report {
    /// The `jvm` Function is to be offered: there is a JVM, or was until a moment ago.
    pub function: bool,
    pub charts: Vec<Chart>,
}
