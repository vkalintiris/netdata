// SPDX-License-Identifier: GPL-3.0-or-later
//! The system information as the API, the stream handshake, the database, Cloud and the streaming Function see it.

use nd_text::{JsonWriter, url};

use crate::info::{SystemField, SystemInfo};

use SystemField as F;

/// The names under which `rrdhost_system_info_foreach()` hands the fields to the database, in its order.
const STORED: [SystemField; 27] = [
    F::ContainerOsName,
    F::ContainerOsId,
    F::ContainerOsIdLike,
    F::ContainerOsVersion,
    F::ContainerOsVersionId,
    F::ContainerOsDetection,
    F::HostOsName,
    F::HostOsId,
    F::HostOsIdLike,
    F::HostOsVersion,
    F::HostOsVersionId,
    F::HostOsDetection,
    F::KernelName,
    F::HostCores,
    F::HostCpuFreq,
    F::HostRamTotal,
    F::HostDiskSpace,
    F::KernelVersion,
    F::Architecture,
    F::Virtualization,
    F::VirtDetection,
    F::Container,
    F::ContainerDetection,
    F::IsK8sNode,
    F::NetworkDefaultIface,
    F::NetworkDefaultIfaceIp,
    F::NetworkDefaultIfaceDetection,
];

/// The handshake of a child, in order. The host's operating system goes out as `NETDATA_SYSTEM_OS_*`, which the
/// parent renames back.
const STREAM: [(&str, SystemField); 27] = [
    ("&NETDATA_INSTANCE_CLOUD_TYPE", F::CloudProviderType),
    (
        "&NETDATA_INSTANCE_CLOUD_INSTANCE_TYPE",
        F::CloudInstanceType,
    ),
    (
        "&NETDATA_INSTANCE_CLOUD_INSTANCE_REGION",
        F::CloudInstanceRegion,
    ),
    ("&NETDATA_SYSTEM_OS_NAME", F::HostOsName),
    ("&NETDATA_SYSTEM_OS_ID", F::HostOsId),
    ("&NETDATA_SYSTEM_OS_ID_LIKE", F::HostOsIdLike),
    ("&NETDATA_SYSTEM_OS_VERSION", F::HostOsVersion),
    ("&NETDATA_SYSTEM_OS_VERSION_ID", F::HostOsVersionId),
    ("&NETDATA_SYSTEM_OS_DETECTION", F::HostOsDetection),
    ("&NETDATA_HOST_IS_K8S_NODE", F::IsK8sNode),
    ("&NETDATA_SYSTEM_KERNEL_NAME", F::KernelName),
    ("&NETDATA_SYSTEM_KERNEL_VERSION", F::KernelVersion),
    ("&NETDATA_SYSTEM_ARCHITECTURE", F::Architecture),
    ("&NETDATA_SYSTEM_VIRTUALIZATION", F::Virtualization),
    ("&NETDATA_SYSTEM_VIRT_DETECTION", F::VirtDetection),
    ("&NETDATA_SYSTEM_CONTAINER", F::Container),
    ("&NETDATA_SYSTEM_CONTAINER_DETECTION", F::ContainerDetection),
    ("&NETDATA_CONTAINER_OS_NAME", F::ContainerOsName),
    ("&NETDATA_CONTAINER_OS_ID", F::ContainerOsId),
    ("&NETDATA_CONTAINER_OS_ID_LIKE", F::ContainerOsIdLike),
    ("&NETDATA_CONTAINER_OS_VERSION", F::ContainerOsVersion),
    ("&NETDATA_CONTAINER_OS_VERSION_ID", F::ContainerOsVersionId),
    ("&NETDATA_CONTAINER_OS_DETECTION", F::ContainerOsDetection),
    ("&NETDATA_SYSTEM_CPU_LOGICAL_CPU_COUNT", F::HostCores),
    ("&NETDATA_SYSTEM_CPU_FREQ", F::HostCpuFreq),
    ("&NETDATA_SYSTEM_TOTAL_RAM", F::HostRamTotal),
    ("&NETDATA_SYSTEM_TOTAL_DISK_SIZE", F::HostDiskSpace),
];

/// A column of the `netdata-streaming` Function. Columns with a group-by title are also the filterable ones.
#[derive(Clone, Copy, Debug)]
pub struct StreamingColumn {
    pub key: &'static str,
    pub name: &'static str,
    pub group_by: Option<&'static str>,
    pub field: SystemField,
}

const fn column(
    key: &'static str,
    name: &'static str,
    group_by: Option<&'static str>,
    field: SystemField,
) -> StreamingColumn {
    StreamingColumn {
        key,
        name,
        group_by,
        field,
    }
}

/// The system columns of the `netdata-streaming` Function, in column order.
#[rustfmt::skip]
pub const STREAMING_COLUMNS: [StreamingColumn; 27] = [
    column("OSName", "The name of the host's operating system", Some("O/S Name"), F::HostOsName),
    column("OSId", "The identifier of the host's operating system", Some("O/S ID"), F::HostOsId),
    column("OSIdLike", "The ID-like string for the host's OS", Some("O/S ID Like"), F::HostOsIdLike),
    column("OSVersion", "The version of the host's operating system", Some("O/S Version"), F::HostOsVersion),
    column("OSVersionId", "The version identifier of the host's OS", Some("O/S Version ID"), F::HostOsVersionId),
    column("OSDetection", "Details about host OS detection", Some("O/S Detection"), F::HostOsDetection),
    column("CPUCores", "The number of CPU cores in the host", Some("CPU Cores"), F::HostCores),
    column("DiskSpace", "The total disk space available on the host", None, F::HostDiskSpace),
    column("CPUFreq", "The CPU frequency of the host", None, F::HostCpuFreq),
    column("RAMTotal", "The total RAM available on the host", None, F::HostRamTotal),
    column("ContainerOSName", "The name of the container's operating system", Some("Container O/S Name"), F::ContainerOsName),
    column("ContainerOSId", "The identifier of the container's operating system", Some("Container O/S ID"), F::ContainerOsId),
    column("ContainerOSIdLike", "The ID-like string for the container's OS", Some("Container O/S ID Like"), F::ContainerOsIdLike),
    column("ContainerOSVersion", "The version of the container's OS", Some("Container O/S Version"), F::ContainerOsVersion),
    column("ContainerOSVersionId", "The version identifier of the container's OS", Some("Container O/S Version ID"), F::ContainerOsVersionId),
    column("ContainerOSDetection", "Details about container OS detection", Some("Container O/S Detection"), F::ContainerOsDetection),
    column("IsK8sNode", "Whether this node is part of a Kubernetes cluster", Some("Kubernetes Nodes"), F::IsK8sNode),
    column("KernelName", "The kernel name", Some("Kernel Name"), F::KernelName),
    column("KernelVersion", "The kernel version", Some("Kernel Version"), F::KernelVersion),
    column("Architecture", "The system architecture", Some("Architecture"), F::Architecture),
    column("Virtualization", "The virtualization technology in use", Some("Virtualization Technology"), F::Virtualization),
    column("VirtDetection", "Details about virtualization detection", Some("Virtualization Detection"), F::VirtDetection),
    column("Container", "Container type information", Some("Container"), F::Container),
    column("ContainerDetection", "Details about container detection", Some("Container Detection"), F::ContainerDetection),
    column("CloudProviderType", "The type of cloud provider", Some("Cloud Provider Type"), F::CloudProviderType),
    column("CloudInstanceType", "The type of cloud instance", Some("Cloud Instance Type"), F::CloudInstanceType),
    column("CloudInstanceRegion", "The region of the cloud instance", Some("Cloud Instance Region"), F::CloudInstanceRegion),
];

/// What the node information sent to Cloud takes from the system information.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NodeInfo<'a> {
    pub os_name: Option<&'a str>,
    pub os_version: Option<&'a str>,
    pub kernel_name: Option<&'a str>,
    pub kernel_version: Option<&'a str>,
    pub architecture: Option<&'a str>,
    pub cpus: u32,
    pub cpu_frequency: &'a str,
    pub memory: &'a str,
    pub disk_space: &'a str,
    pub virtualization_type: &'a str,
    pub container_type: &'a str,
    pub ml_capable: bool,
    pub ml_enabled: bool,
}

impl SystemInfo {
    /// `rrdhost_system_info_to_json_v1()`: members of the object the writer is in.
    pub fn to_json_v1(&self, w: &mut JsonWriter) {
        for (key, field) in [
            ("os_name", F::HostOsName),
            ("os_id", F::HostOsId),
            ("os_id_like", F::HostOsIdLike),
            ("os_version", F::HostOsVersion),
            ("os_version_id", F::HostOsVersionId),
            ("os_detection", F::HostOsDetection),
            ("cores_total", F::HostCores),
            ("total_disk_space", F::HostDiskSpace),
            ("cpu_freq", F::HostCpuFreq),
            ("ram_total", F::HostRamTotal),
        ] {
            w.member_add_string_or_empty(key, self.get(field));
        }
        for (key, field) in [
            ("container_os_name", F::ContainerOsName),
            ("container_os_id", F::ContainerOsId),
            ("container_os_id_like", F::ContainerOsIdLike),
            ("container_os_version", F::ContainerOsVersion),
            ("container_os_version_id", F::ContainerOsVersionId),
            ("container_os_detection", F::ContainerOsDetection),
            ("is_k8s_node", F::IsK8sNode),
        ] {
            w.member_add_string_or_omit(key, self.get(field));
        }
        for (key, field) in [
            ("kernel_name", F::KernelName),
            ("kernel_version", F::KernelVersion),
            ("architecture", F::Architecture),
            ("virtualization", F::Virtualization),
            ("virt_detection", F::VirtDetection),
            ("container", F::Container),
            ("container_detection", F::ContainerDetection),
        ] {
            w.member_add_string_or_empty(key, self.get(field));
        }
        for (key, field) in [
            ("cloud_provider_type", F::CloudProviderType),
            ("cloud_instance_type", F::CloudInstanceType),
            ("cloud_instance_region", F::CloudInstanceRegion),
        ] {
            w.member_add_string_or_omit(key, self.get(field));
        }
    }

    /// `rrdhost_system_info_to_json_v2()`: the `hw` and `os` members.
    pub fn to_json_v2(&self, w: &mut JsonWriter) {
        w.member_add_object("hw");
        for (key, field) in [
            ("architecture", F::Architecture),
            ("cpu_frequency", F::HostCpuFreq),
            ("cpus", F::HostCores),
            ("memory", F::HostRamTotal),
            ("disk_space", F::HostDiskSpace),
            ("virtualization", F::Virtualization),
            ("container", F::Container),
        ] {
            w.member_add_string_or_empty(key, self.get(field));
        }
        w.object_close();

        w.member_add_object("os");
        w.member_add_string_or_empty("id", self.get(F::HostOsId));
        w.member_add_string_or_empty("nm", self.get(F::HostOsName));
        w.member_add_string_or_empty("v", self.get(F::HostOsVersion));
        w.member_add_object("kernel");
        w.member_add_string_or_empty("nm", self.get(F::KernelName));
        w.member_add_string_or_empty("v", self.get(F::KernelVersion));
        w.object_close();
        w.object_close();
    }

    /// `rrdhost_system_info_to_url_encode_stream()`: appended to the query of the stream handshake.
    pub fn to_url_encode_stream(&self, out: &mut Vec<u8>) {
        let flags = format!(
            "&ml_capable={}&ml_enabled={}&mc_version={}",
            u8::from(self.ml_capable),
            u8::from(self.ml_enabled),
            self.mc_version
        );
        out.extend_from_slice(flags.as_bytes());
        for (key, field) in STREAM {
            url::key_value_into(out, key, self.get(field).unwrap_or(""));
        }
    }

    /// `rrdhost_system_info_foreach()`: the pairs the database keeps, absent ones included.
    pub fn stored(&self) -> impl Iterator<Item = (&'static str, Option<&str>)> {
        STORED
            .iter()
            .filter_map(|&field| field.description().key.map(|key| (key, self.get(field))))
    }

    /// `rrdhost_system_info_to_node_info()`.
    pub fn node_info(&self) -> NodeInfo<'_> {
        NodeInfo {
            os_name: self.get(F::HostOsName),
            os_version: self.get(F::HostOsVersion),
            kernel_name: self.get(F::KernelName),
            kernel_version: self.get(F::KernelVersion),
            architecture: self.get(F::Architecture),
            cpus: self
                .get(F::HostCores)
                .and_then(|cores| cores.trim().parse().ok())
                .unwrap_or(0),
            cpu_frequency: self.get(F::HostCpuFreq).unwrap_or("0"),
            memory: self.get(F::HostRamTotal).unwrap_or("0"),
            disk_space: self.get(F::HostDiskSpace).unwrap_or("0"),
            virtualization_type: self.get(F::Virtualization).unwrap_or("unknown"),
            container_type: self.get(F::Container).unwrap_or("unknown"),
            ml_capable: self.ml_capable,
            ml_enabled: self.ml_enabled,
        }
    }
}
