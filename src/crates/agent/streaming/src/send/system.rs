// SPDX-License-Identifier: GPL-3.0-or-later
use nd_stream_proto::handshake::SystemInfo as Sent;
use nd_system_info::{SystemField, SystemInfo};

/// The fields that go into the request of a child.
pub(crate) fn for_handshake(info: &SystemInfo) -> Sent {
    let text = |field| info.get(field).unwrap_or_default().to_string();
    Sent {
        ml_capable: info.ml_capable,
        ml_enabled: info.ml_enabled,
        mc_version: info.mc_version,
        cloud_provider_type: text(SystemField::CloudProviderType),
        cloud_instance_type: text(SystemField::CloudInstanceType),
        cloud_instance_region: text(SystemField::CloudInstanceRegion),
        host_os_name: text(SystemField::HostOsName),
        host_os_id: text(SystemField::HostOsId),
        host_os_id_like: text(SystemField::HostOsIdLike),
        host_os_version: text(SystemField::HostOsVersion),
        host_os_version_id: text(SystemField::HostOsVersionId),
        host_os_detection: text(SystemField::HostOsDetection),
        is_k8s_node: text(SystemField::IsK8sNode),
        kernel_name: text(SystemField::KernelName),
        kernel_version: text(SystemField::KernelVersion),
        architecture: text(SystemField::Architecture),
        virtualization: text(SystemField::Virtualization),
        virt_detection: text(SystemField::VirtDetection),
        container: text(SystemField::Container),
        container_detection: text(SystemField::ContainerDetection),
        container_os_name: text(SystemField::ContainerOsName),
        container_os_id: text(SystemField::ContainerOsId),
        container_os_id_like: text(SystemField::ContainerOsIdLike),
        container_os_version: text(SystemField::ContainerOsVersion),
        container_os_version_id: text(SystemField::ContainerOsVersionId),
        container_os_detection: text(SystemField::ContainerOsDetection),
        host_cores: text(SystemField::HostCores),
        host_cpu_freq: text(SystemField::HostCpuFreq),
        host_ram_total: text(SystemField::HostRamTotal),
        host_disk_space: text(SystemField::HostDiskSpace),
    }
}
