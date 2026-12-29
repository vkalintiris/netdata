// SPDX-License-Identifier: GPL-3.0-or-later
//! Network interfaces that belong to containers.
//!
//! The cgroups module finds out which interface of the host is the other end of one inside a container, and calls
//! [`Interfaces::assign`]. The module of `/proc/net/dev` then shows the interface among the charts of the container, and
//! publishes its traffic in the [`ContainerInterface`], of which cgroups keeps a reference.

use std::{
    collections::HashMap,
    sync::{
        Arc, PoisonError, RwLock,
        atomic::{AtomicU64, Ordering::Relaxed},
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

/// By the names on the host.
#[derive(Default)]
pub struct Interfaces(RwLock<HashMap<String, Arc<ContainerInterface>>>);

impl Interfaces {
    /// Moves the charts of `host_device` into those of a container.
    pub fn assign(&self, host_device: &str, container: Arc<ContainerInterface>) {
        let mut all = self.0.write().unwrap_or_else(PoisonError::into_inner);
        all.insert(host_device.into(), container);
    }
    /// The container is gone. Charts that were moved stay where they are until the interface is gone too.
    pub fn release(&self, host_device: &str) {
        let mut all = self.0.write().unwrap_or_else(PoisonError::into_inner);
        all.remove(host_device);
    }
    pub fn container_of(&self, host_device: &str) -> Option<Arc<ContainerInterface>> {
        let all = self.0.read().unwrap_or_else(PoisonError::into_inner);
        all.get(host_device).cloned()
    }
}
