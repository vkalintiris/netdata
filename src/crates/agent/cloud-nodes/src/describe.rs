// SPDX-License-Identifier: GPL-3.0-or-later
//! A node in the words of Cloud.

use std::collections::BTreeSet;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::Arc;

use nd_cloud::proto::{Collector, Function, MachineLearningInfo, NodeInfo};
use nd_functions::{HostFunctions, ManifestFunction};
use nd_model::{Host, HostInfo, Labels, SlotId};
use uuid::Uuid;

use crate::Settings;

pub(crate) fn functions_of(host: &Host) -> Option<Arc<HostFunctions>> {
    host.slots.get(SlotId::Functions)
}

pub(crate) fn with_info<T>(
    host: &Host,
    info: &HostInfo,
    labels: &Labels,
    settings: &Settings,
    then: impl FnOnce(NodeInfo<'_>) -> T,
) -> T {
    let system = info.system.node_info();
    fn bytes(value: Option<&str>) -> &[u8] {
        value.unwrap_or_default().as_bytes()
    }
    let labels: Vec<_> = labels
        .iter()
        .map(|label| (label.name.as_bytes(), label.value.as_bytes()))
        .collect();
    // the plugins of a virtual node are ours
    let is_ours = host.is_localhost || host.is_virtual();
    let version = match is_ours || info.program_version.is_empty() {
        true => &settings.version,
        false => &*info.program_version,
    };
    then(NodeInfo {
        name: info.hostname.as_bytes(),
        os: info.os.as_bytes(),
        os_name: bytes(system.os_name),
        os_version: bytes(system.os_version),
        kernel_name: bytes(system.kernel_name),
        kernel_version: bytes(system.kernel_version),
        architecture: bytes(system.architecture),
        cpus: system.cpus,
        cpu_frequency: system.cpu_frequency.as_bytes(),
        memory: system.memory.as_bytes(),
        disk_space: system.disk_space.as_bytes(),
        version: version.as_bytes(),
        release_channel: settings.release_channel.as_bytes(),
        timezone: info.abbreviated_timezone.as_bytes(),
        virtualization_type: system.virtualization_type.as_bytes(),
        container_type: system.container_type.as_bytes(),
        custom_info: settings.custom_info.as_bytes(),
        machine_guid: host.machine_guid_text.as_bytes(),
        host_labels: &labels,
        ml_info: MachineLearningInfo {
            ml_capable: system.ml_capable,
            ml_enabled: system.ml_enabled,
        },
    })
}

/// The plugins and modules that collect the node now, each pair once.
pub(crate) fn with_collectors<T>(host: &Host, then: impl FnOnce(&[Collector<'_>]) -> T) -> T {
    let charts = host.charts();
    let mut pairs = BTreeSet::new();
    for chart in charts.iter().filter(|c| c.is_available_for_viewers()) {
        let info = chart.info();
        pairs.insert((info.plugin.clone(), info.module.clone()));
    }
    let collectors: Vec<_> = pairs
        .iter()
        .map(|(plugin, module)| Collector {
            plugin: plugin.as_bytes(),
            module: module.as_bytes(),
        })
        .collect();
    then(&collectors)
}

pub(crate) fn with_functions<T>(
    manifest: &[ManifestFunction],
    then: impl FnOnce(&[Function<'_>]) -> T,
) -> T {
    let functions: Vec<_> = manifest
        .iter()
        .map(|f| Function {
            name: f.name.as_bytes(),
            help: f.help.as_bytes(),
            tags: f.tags.as_bytes(),
            priority: i32::try_from(f.priority).unwrap_or(i32::MAX),
            version: f.version,
            access: f.access.0,
        })
        .collect();
    then(&functions)
}

/// Of all that a manifest says, but its time.
pub(crate) fn hash_of(node_id: &Uuid, manifest: &[ManifestFunction]) -> u64 {
    let mut hasher = DefaultHasher::new();
    node_id.hash(&mut hasher);
    for f in manifest {
        (&f.name, &f.help, &f.tags, f.access, f.priority, f.version).hash(&mut hasher);
    }
    hasher.finish()
}
