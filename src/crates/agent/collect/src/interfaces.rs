// SPDX-License-Identifier: GPL-3.0-or-later
//! Network interfaces that belong to containers.
//!
//! The cgroups module finds out which interface of the host is the other end of one inside a container, and calls
//! [`Interfaces::assign`]. The module of `/proc/net/dev` then shows the interface among the charts of the container, and
//! publishes its traffic in the [`ContainerInterface`], of which cgroups keeps a reference.
//!
//! Containers that share a network namespace have the same interfaces. Each of them claims them, and one owns each.

use std::{
    collections::HashMap,
    sync::{
        Arc, PoisonError, RwLock,
        atomic::{AtomicBool, AtomicU64, Ordering::Relaxed},
    },
};

use crate::Label;

/// An interface as its container sees it.
#[derive(Debug)]
pub struct ContainerInterface {
    /// Its name inside the container, as `eth0`.
    pub device: String,
    /// The type of the charts of the container, as `cgroup_web`.
    pub type_id: String,
    /// What the contexts start with: `k8s.` or nothing.
    pub context: String,
    /// Those of the container.
    pub labels: Vec<Label>,
    traffic: [AtomicU64; 2],
}

impl ContainerInterface {
    pub fn new(device: String, type_id: String, context: String, labels: Vec<Label>) -> Arc<Self> {
        let none = || AtomicU64::new(f64::NAN.to_bits());
        Arc::new(Self {
            device,
            type_id,
            context,
            labels,
            traffic: [none(), none()],
        })
    }
    /// Kilobits per second that the container received and sent, both positive. NaN while nothing is known, and after the
    /// interface is gone.
    pub fn traffic(&self) -> (f64, f64) {
        let [received, sent] = &self.traffic;
        let get = |of: &AtomicU64| f64::from_bits(of.load(Relaxed));
        (get(received), get(sent))
    }
    pub(crate) fn set_traffic(&self, received: f64, sent: f64) {
        for (to, value) in self.traffic.iter().zip([received, sent]) {
            to.store(value.to_bits(), Relaxed);
        }
    }
}

/// The claims on one interface of the host. There is at least one.
#[derive(Default)]
struct Claimed {
    /// Those of the living containers, in the order they came.
    claims: Vec<Arc<ContainerInterface>>,
    /// The place in `claims` of the one that has the interface.
    owner: usize,
    /// There are charts of the interface under a container, so a later claim does not take it from its owner.
    charted: AtomicBool,
}

impl Claimed {
    fn owner(&self) -> Option<Arc<ContainerInterface>> {
        self.claims.get(self.owner).cloned()
    }
}

/// By the names on the host.
#[derive(Default)]
pub struct Interfaces(RwLock<HashMap<String, Claimed>>);

impl Interfaces {
    /// A container has `host_device`. Until there are charts of it the last claim wins; then the owner keeps it for as
    /// long as it lives. A claim of the same charts takes the place of the earlier one: it is the same container, or its
    /// successor of the same name.
    pub fn assign(&self, host_device: &str, container: Arc<ContainerInterface>) {
        let mut all = self.0.write().unwrap_or_else(PoisonError::into_inner);
        let claimed = all.entry(host_device.into()).or_default();
        let same = |known: &Arc<ContainerInterface>| {
            known.type_id == container.type_id && known.device == container.device
        };
        let found = claimed.claims.iter().position(same);
        let at = found.unwrap_or(claimed.claims.len());
        match claimed.claims.get_mut(at) {
            Some(earlier) => *earlier = container,
            None => claimed.claims.push(container),
        }
        if !*claimed.charted.get_mut() {
            claimed.owner = at;
        }
    }

    /// These containers are gone. An interface of which one was the owner goes to the first of the others that claimed
    /// it. Without others, charts that were moved stay where they are until the interface is gone too. All that are gone
    /// at once are released together, so that none of them is an owner in between.
    pub fn release<'a>(
        &self,
        gone: impl IntoIterator<Item = (&'a str, &'a Arc<ContainerInterface>)>,
    ) {
        let mut all = self.0.write().unwrap_or_else(PoisonError::into_inner);
        for (host_device, container) in gone {
            let Some(claimed) = all.get_mut(host_device) else {
                continue;
            };
            let same = |known: &Arc<ContainerInterface>| Arc::ptr_eq(known, container);
            let Some(at) = claimed.claims.iter().position(same) else {
                continue;
            };
            claimed.claims.remove(at);
            if at == claimed.owner {
                claimed.owner = 0;
            } else if at < claimed.owner {
                claimed.owner -= 1;
            }
            if claimed.claims.is_empty() {
                all.remove(host_device);
            }
        }
    }

    /// The owner of `host_device`.
    pub fn container_of(&self, host_device: &str) -> Option<Arc<ContainerInterface>> {
        let all = self.0.read().unwrap_or_else(PoisonError::into_inner);
        all.get(host_device)?.owner()
    }

    /// The owner, for the module that is about to chart the interface under it.
    pub(crate) fn chart_under(&self, host_device: &str) -> Option<Arc<ContainerInterface>> {
        let all = self.0.read().unwrap_or_else(PoisonError::into_inner);
        let claimed = all.get(host_device)?;
        claimed.charted.store(true, Relaxed);
        claimed.owner()
    }
}
