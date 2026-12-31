// SPDX-License-Identifier: GPL-3.0-or-later
//! What the cgroup of a process says about it: which container, service or user it belongs to, and what that is called.
//!
//! A [`Cgroup`] is what `apps.plugin` answers for a process. [`Placement::of`] makes of it the fields that tables and
//! topologies show. `classify` decides what kind of thing the cgroup is, `labels` reads names out of the labels of
//! containers and pods.
//!
//! The words here are read by dashboards, and names become the identity of actors in topologies: change none.

mod classify;
mod labels;
mod placement;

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

impl Cgroup {
    /// The value of a label that is there and not empty.
    fn label(&self, name: &str) -> Option<&str> {
        let (_, value) = self.labels.iter().find(|(key, _)| key == name)?;
        (!value.is_empty()).then_some(value)
    }
}

/// How much is known of a cgroup.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    Known,
    /// The root: the process is in no group.
    HostRoot,
    /// It will not become known.
    UnknownPermanent,
    /// It is new; ask again.
    RetryLater,
}

impl Status {
    fn as_str(self) -> &'static str {
        match self {
            Self::Known => "known",
            Self::HostRoot => "host_root",
            Self::UnknownPermanent => "unknown_permanent",
            Self::RetryLater => "retry_later",
        }
    }
}

/// Who made the cgroup.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Orchestrator {
    Unknown,
    Systemd,
    Docker,
    Kubernetes,
    Kvm,
    Lxc,
    Podman,
    Nspawn,
}
