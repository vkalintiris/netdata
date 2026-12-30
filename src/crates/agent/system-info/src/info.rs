// SPDX-License-Identifier: GPL-3.0-or-later
use nd_text::sanitize::{RRD_STRING, text_sanitize};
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
    pub(crate) numeric: bool,
    /// It is detected again while the daemon runs.
    pub runtime: bool,
}

impl SystemField {
    pub(crate) fn description(self) -> &'static FieldDescription {
        &SYSTEM_FIELDS[self as usize]
    }

    pub(crate) fn from_key(key: &str) -> Option<Self> {
        SYSTEM_FIELDS
            .iter()
            .find(|d| d.key == Some(key))
            .map(|d| d.field)
    }
}

/// `rrdhost_system_info_label_is_owned()`: the label is written from the system information.
pub fn label_is_owned(name: &str) -> bool {
    SYSTEM_FIELDS.iter().any(|d| d.label == Some(name))
}

/// `rrdhost_system_info_label_is_runtime()`.
pub fn label_is_runtime(name: &str) -> bool {
    SYSTEM_FIELDS
        .iter()
        .any(|d| d.runtime && d.label == Some(name))
}

/// Exported by `system-info.sh` without a field to keep it in.
const AUXILIARY_KEYS: [&str; 1] = ["NETDATA_PROTOCOL_VERSION"];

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

/// Updates from detection, labels and hardware.
impl SystemInfo {
    /// `rrdhost_system_info_set_by_name()`: the value under its environment name. False for a name that is not
    /// known. The name of the host's operating system is sanitized; bytes that are not UTF-8 are replaced elsewhere.
    pub fn set_by_name(&mut self, name: &str, value: impl AsRef<[u8]>) -> bool {
        let value = value.as_ref();
        let Some(field) = SystemField::from_key(name) else {
            return AUXILIARY_KEYS.contains(&name);
        };
        if field == SystemField::HostOsName {
            let clean = text_sanitize(value, value.len() * 2 + 1, &RRD_STRING, true, "").text;
            self.set(field, Some(&String::from_utf8_lossy(&clean)));
        } else {
            self.set(field, Some(&String::from_utf8_lossy(value)));
        }
        true
    }

    /// `rrdhost_system_info_update_from_labels()`: the runtime fields a streamed host advertises as labels. A label
    /// that was there and is gone clears its field. Pass `|_| None` when there are no old labels.
    pub fn update_from_labels(
        &mut self,
        old: impl Fn(&str) -> Option<String>,
        new: impl Fn(&str) -> Option<String>,
    ) -> bool {
        self.import_labels(&old, &new, true)
    }

    /// `rrdhost_system_info_update_all_from_labels()`: every field that has a label, for virtual nodes.
    pub fn update_all_from_labels(
        &mut self,
        old: impl Fn(&str) -> Option<String>,
        new: impl Fn(&str) -> Option<String>,
    ) -> bool {
        self.import_labels(&old, &new, false)
    }

    fn import_labels(
        &mut self,
        old: &dyn Fn(&str) -> Option<String>,
        new: &dyn Fn(&str) -> Option<String>,
        runtime_only: bool,
    ) -> bool {
        let mut changed = false;
        for d in &SYSTEM_FIELDS {
            let Some(label) = d.label else { continue };
            if runtime_only && !d.runtime {
                continue;
            }
            let value = new(label);
            // unchanged labels are applied again: a reconnect may have brought a fresh handshake
            if value.is_none() && old(label).is_none() {
                continue;
            }
            changed |= self.set(d.field, value.as_deref());
            if label == "_os_name" {
                let name = match value.as_deref() {
                    Some(_) if is_windows(new) => Some("Microsoft Windows"),
                    other => other,
                };
                changed |= self.set(SystemField::HostOsName, name);
            }
        }
        changed
    }

    /// `rrdhost_system_info_from_host_labels()`: the system of a virtual node.
    pub fn from_labels(labels: impl Fn(&str) -> Option<String>) -> Self {
        let mut info = Self {
            hops: 1,
            ..Self::default()
        };
        info.import_labels(&|_| None, &labels, false);
        if is_windows(&labels) {
            info.set(SystemField::HostOsName, Some("Microsoft Windows"));
        }
        info
    }

    /// `rrdhost_system_info_to_rrdlabels()`: the labels, all of automatic source. The label set sanitizes them.
    pub fn to_labels(&self, mut add: impl FnMut(&'static str, &str)) {
        for d in &SYSTEM_FIELDS {
            let mut value = self.get(d.field);
            if d.field == SystemField::HostOsLabelName && value.is_none() {
                value = self.get(SystemField::HostOsName);
            }
            if let (Some(label), Some(value)) = (d.label, value) {
                add(label, value);
            }
        }
    }

    /// The hardware, as the status file knows it (DMI). Empty and absent values change nothing.
    pub fn set_hardware(
        &mut self,
        product_id: Option<&str>,
        product_name: Option<&str>,
        sys_vendor: Option<&str>,
        product_type: Option<&str>,
    ) {
        for (field, value) in [
            (SystemField::HwProductId, product_id),
            (SystemField::HwProductName, product_name),
            (SystemField::HwSysVendor, sys_vendor),
            (SystemField::HwProductType, product_type),
        ] {
            if let Some(value) = value.filter(|v| !v.is_empty()) {
                self.set(field, Some(value));
            }
        }
    }
}

fn is_windows(labels: &dyn Fn(&str) -> Option<String>) -> bool {
    labels("_os").is_some_and(|family| family.eq_ignore_ascii_case("windows"))
}
#[cfg(test)]
mod tests;
