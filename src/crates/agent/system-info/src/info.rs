// SPDX-License-Identifier: GPL-3.0-or-later
/// What is known about a system, one text for each field. The order is that of the C daemon.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum SystemField {
    CloudProviderType,
    CloudInstanceType,
    CloudInstanceRegion,
    HostOsName,
    HostOsId,
    HostOsIdLike,
    HostOsVersion,
    HostOsVersionId,
    HostOsDetection,
    HostOsLabelName,
    HostOsLabelVersion,
    HostOsLabelRelease,
    HostOsLabelCodename,
    HostOsLabelEdition,
    HostOsLabelBuild,
    HostL4tVersion,
    HostCores,
    HostCpuFreq,
    HostCpuModel,
    HostRamTotal,
    HostDiskSpace,
    ContainerOsName,
    ContainerOsId,
    ContainerOsIdLike,
    ContainerOsVersion,
    ContainerOsVersionId,
    ContainerOsDetection,
    KernelName,
    KernelVersion,
    Architecture,
    Virtualization,
    VirtDetection,
    Container,
    ContainerDetection,
    IsK8sNode,
    InstallType,
    PrebuiltArch,
    PrebuiltDist,
    NetworkDefaultIface,
    NetworkDefaultIfaceIp,
    NetworkDefaultIfaceDetection,
    HwProductId,
    HwProductName,
    HwSysVendor,
    HwProductType,
}

/// How a field is called outside, and how it changes.
#[derive(Clone, Copy, Debug)]
pub struct FieldDescription {
    pub field: SystemField,
    /// In the output of `system-info.sh`, in the handshake of a child and in the database.
    pub key: Option<&'static str>,
    pub label: Option<&'static str>,
    pub numeric: bool,
    /// It is detected again while the daemon runs.
    pub runtime: bool,
}

const fn field(
    field: SystemField,
    key: Option<&'static str>,
    label: Option<&'static str>,
    numeric: bool,
    runtime: bool,
) -> FieldDescription {
    FieldDescription {
        field,
        key,
        label,
        numeric,
        runtime,
    }
}

pub const SYSTEM_FIELDS: [FieldDescription; 45] = [
    field(
        SystemField::CloudProviderType,
        Some("NETDATA_INSTANCE_CLOUD_TYPE"),
        Some("_cloud_provider_type"),
        false,
        false,
    ),
    field(
        SystemField::CloudInstanceType,
        Some("NETDATA_INSTANCE_CLOUD_INSTANCE_TYPE"),
        Some("_cloud_instance_type"),
        false,
        false,
    ),
    field(
        SystemField::CloudInstanceRegion,
        Some("NETDATA_INSTANCE_CLOUD_INSTANCE_REGION"),
        Some("_cloud_instance_region"),
        false,
        false,
    ),
    field(
        SystemField::HostOsName,
        Some("NETDATA_HOST_OS_NAME"),
        None,
        false,
        false,
    ),
    field(
        SystemField::HostOsId,
        Some("NETDATA_HOST_OS_ID"),
        None,
        false,
        false,
    ),
    field(
        SystemField::HostOsIdLike,
        Some("NETDATA_HOST_OS_ID_LIKE"),
        None,
        false,
        false,
    ),
    field(
        SystemField::HostOsVersion,
        Some("NETDATA_HOST_OS_VERSION"),
        Some("_os_version"),
        false,
        false,
    ),
    field(
        SystemField::HostOsVersionId,
        Some("NETDATA_HOST_OS_VERSION_ID"),
        None,
        false,
        false,
    ),
    field(
        SystemField::HostOsDetection,
        Some("NETDATA_HOST_OS_DETECTION"),
        None,
        false,
        false,
    ),
    field(
        SystemField::HostOsLabelName,
        Some("NETDATA_HOST_OS_LABEL_NAME"),
        Some("_os_name"),
        false,
        false,
    ),
    field(
        SystemField::HostOsLabelVersion,
        Some("NETDATA_HOST_OS_LABEL_VERSION"),
        Some("_os_marketing_version"),
        false,
        false,
    ),
    field(
        SystemField::HostOsLabelRelease,
        Some("NETDATA_HOST_OS_LABEL_RELEASE"),
        Some("_os_release"),
        false,
        false,
    ),
    field(
        SystemField::HostOsLabelCodename,
        Some("NETDATA_HOST_OS_LABEL_CODENAME"),
        Some("_os_codename"),
        false,
        false,
    ),
    field(
        SystemField::HostOsLabelEdition,
        Some("NETDATA_HOST_OS_LABEL_EDITION"),
        Some("_os_edition"),
        false,
        false,
    ),
    field(
        SystemField::HostOsLabelBuild,
        Some("NETDATA_HOST_OS_LABEL_BUILD"),
        Some("_os_build"),
        false,
        false,
    ),
    field(
        SystemField::HostL4tVersion,
        Some("NETDATA_SYSTEM_L4T_VERSION"),
        Some("_system_l4t_version"),
        false,
        false,
    ),
    field(
        SystemField::HostCores,
        Some("NETDATA_SYSTEM_CPU_LOGICAL_CPU_COUNT"),
        Some("_system_cores"),
        true,
        true,
    ),
    field(
        SystemField::HostCpuFreq,
        Some("NETDATA_SYSTEM_CPU_FREQ"),
        Some("_system_cpu_freq"),
        true,
        false,
    ),
    field(
        SystemField::HostCpuModel,
        Some("NETDATA_SYSTEM_CPU_MODEL"),
        Some("_system_cpu_model"),
        false,
        false,
    ),
    field(
        SystemField::HostRamTotal,
        Some("NETDATA_SYSTEM_TOTAL_RAM"),
        Some("_system_ram_total"),
        true,
        true,
    ),
    field(
        SystemField::HostDiskSpace,
        Some("NETDATA_SYSTEM_TOTAL_DISK_SIZE"),
        Some("_system_disk_space"),
        true,
        true,
    ),
    field(
        SystemField::ContainerOsName,
        Some("NETDATA_CONTAINER_OS_NAME"),
        None,
        false,
        false,
    ),
    field(
        SystemField::ContainerOsId,
        Some("NETDATA_CONTAINER_OS_ID"),
        None,
        false,
        false,
    ),
    field(
        SystemField::ContainerOsIdLike,
        Some("NETDATA_CONTAINER_OS_ID_LIKE"),
        None,
        false,
        false,
    ),
    field(
        SystemField::ContainerOsVersion,
        Some("NETDATA_CONTAINER_OS_VERSION"),
        None,
        false,
        false,
    ),
    field(
        SystemField::ContainerOsVersionId,
        Some("NETDATA_CONTAINER_OS_VERSION_ID"),
        None,
        false,
        false,
    ),
    field(
        SystemField::ContainerOsDetection,
        Some("NETDATA_CONTAINER_OS_DETECTION"),
        None,
        false,
        false,
    ),
    field(
        SystemField::KernelName,
        Some("NETDATA_SYSTEM_KERNEL_NAME"),
        None,
        false,
        false,
    ),
    field(
        SystemField::KernelVersion,
        Some("NETDATA_SYSTEM_KERNEL_VERSION"),
        Some("_kernel_version"),
        false,
        false,
    ),
    field(
        SystemField::Architecture,
        Some("NETDATA_SYSTEM_ARCHITECTURE"),
        Some("_architecture"),
        false,
        false,
    ),
    field(
        SystemField::Virtualization,
        Some("NETDATA_SYSTEM_VIRTUALIZATION"),
        Some("_virtualization"),
        false,
        false,
    ),
    field(
        SystemField::VirtDetection,
        Some("NETDATA_SYSTEM_VIRT_DETECTION"),
        Some("_virt_detection"),
        false,
        false,
    ),
    field(
        SystemField::Container,
        Some("NETDATA_SYSTEM_CONTAINER"),
        Some("_container"),
        false,
        false,
    ),
    field(
        SystemField::ContainerDetection,
        Some("NETDATA_SYSTEM_CONTAINER_DETECTION"),
        Some("_container_detection"),
        false,
        false,
    ),
    field(
        SystemField::IsK8sNode,
        Some("NETDATA_HOST_IS_K8S_NODE"),
        Some("_is_k8s_node"),
        false,
        false,
    ),
    field(
        SystemField::InstallType,
        None,
        Some("_install_type"),
        false,
        false,
    ),
    field(
        SystemField::PrebuiltArch,
        None,
        Some("_prebuilt_arch"),
        false,
        false,
    ),
    field(
        SystemField::PrebuiltDist,
        None,
        Some("_prebuilt_dist"),
        false,
        false,
    ),
    field(
        SystemField::NetworkDefaultIface,
        Some("NETDATA_SYSTEM_DEFAULT_INTERFACE_NAME"),
        Some("_net_default_iface"),
        false,
        true,
    ),
    field(
        SystemField::NetworkDefaultIfaceIp,
        Some("NETDATA_SYSTEM_DEFAULT_INTERFACE_IP"),
        Some("_net_default_iface_ip"),
        false,
        true,
    ),
    field(
        SystemField::NetworkDefaultIfaceDetection,
        Some("NETDATA_SYSTEM_DEFAULT_INTERFACE_DETECTION"),
        Some("_net_default_iface_detection"),
        false,
        true,
    ),
    field(
        SystemField::HwProductId,
        None,
        Some("_hw_product_id"),
        false,
        false,
    ),
    field(
        SystemField::HwProductName,
        None,
        Some("_hw_product_name"),
        false,
        false,
    ),
    field(
        SystemField::HwSysVendor,
        None,
        Some("_hw_sys_vendor"),
        false,
        false,
    ),
    field(
        SystemField::HwProductType,
        None,
        Some("_hw_product_type"),
        false,
        false,
    ),
];

/// The system of a host: of this machine, or as a child or a virtual node described it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SystemInfo {
    values: [Option<Box<str>>; SYSTEM_FIELDS.len()],
    /// How many daemons its samples passed through: 0 for this one, 1 for a child or a virtual node.
    pub hops: i16,
    pub ml_capable: bool,
    pub ml_enabled: bool,
    /// The version of the metric correlations.
    pub mc_version: i32,
}

impl Default for SystemInfo {
    fn default() -> Self {
        Self {
            values: [const { None }; SYSTEM_FIELDS.len()],
            hops: 0,
            ml_capable: false,
            ml_enabled: false,
            mc_version: 0,
        }
    }
}

impl SystemInfo {
    pub fn get(&self, field: SystemField) -> Option<&str> {
        self.values[field as usize].as_deref()
    }
    /// Takes the value as it is. True when it changed.
    pub fn set(&mut self, field: SystemField, value: Option<&str>) -> bool {
        let known = &mut self.values[field as usize];
        let changed = known.as_deref() != value;
        if changed {
            *known = value.map(Into::into);
        }
        changed
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_table_is_in_the_order_of_the_fields() {
        for (at, description) in SYSTEM_FIELDS.iter().enumerate() {
            assert_eq!(description.field as usize, at);
        }
    }
}
