// SPDX-License-Identifier: GPL-3.0-or-later
//! What the cgroup of a process says about it: which container, service or user it belongs to, and what that is called.
//!
//! A [`Cgroup`] is what `apps.plugin` answers for a process. [`Placement::of`] makes of it the fields that tables and
//! topologies show, by the rules of the crate `cgroup-rules`.

mod placement;

pub use cgroup_rules::{Orchestrator, Status};
pub use placement::{FIELDS, Placement, PlacementField};

/// What is known of the cgroup of a process.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Cgroup {
    pub status: Status,
    pub orchestrator: Orchestrator,
    /// Empty when it is not known. It starts with `/..` when the reader is in a cgroup namespace of its own.
    pub path: String,
    /// The name that Netdata gives to the cgroup, such as that of the container.
    pub name: String,
    pub labels: Vec<(String, String)>,
}
