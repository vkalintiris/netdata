// SPDX-License-Identifier: GPL-3.0-or-later
//! What is said about a machine with Windows, from what Windows tells. The names and values are those of the C daemon, byte
//! for byte. [`crate::windows`] asks the questions.

use jiff::Timestamp;
use jiff::tz::TimeZone;

use crate::info::SystemInfo;
use crate::runtime::RuntimeDetection;
use crate::script::StartupAnswer;
use crate::timezone::info_at;

/// What `SOFTWARE\Microsoft\Windows NT\CurrentVersion` says. A value that is not there is empty or zero.
#[derive(Default)]
pub(crate) struct Version {
    pub product_name: String,
    /// As `24H2`.
    pub display_version: String,
    pub edition_id: String,
    pub build: u32,
    /// The update of the build.
    pub revision: Option<u32>,
    pub major: u32,
    pub minor: u32,
    pub is_server: bool,
}

/// The strings of the firmware (SMBIOS) that tell what kind of machine it is. Win32_ComputerSystem of WMI, which C asks,
/// has its model and manufacturer from these.
#[derive(Default)]
pub(crate) struct Firmware {
    pub product_name: String,
    pub product_family: String,
    pub vendor: String,
    pub board_name: String,
}

/// The way to the default route.
#[derive(Default)]
pub(crate) enum Route {
    /// Windows could not be asked.
    #[default]
    Unknown,
    /// There is none, or its interface has no address of IPv4.
    Absent,
    Through {
        interface: String,
        address: String,
    },
}

#[derive(Clone, Copy)]
pub(crate) struct Disks {
    /// Bytes of all fixed disks with a letter that told their size.
    pub bytes: u64,
    /// All of them told it.
    pub is_complete: bool,
}

#[derive(Default)]
pub(crate) struct Facts {
    pub version: Version,
    pub firmware: Firmware,
    /// `x86_64` or `ARM64`.
    pub architecture: &'static str,
    pub cpus: Option<usize>,
    pub cpu_mhz: Option<u32>,
    pub cpu_model: Option<String>,
    /// Installed memory in bytes.
    pub ram: Option<u64>,
    pub disks: Option<Disks>,
    /// The variables that Kubernetes gives its containers are there.
    pub is_kubernetes: bool,
    /// The registry has `ContainerType`, which only a container of Windows has.
    pub is_windows_container: bool,
    /// The hypervisor whose guest tools are installed.
    pub guest_tools: Option<&'static str>,
    pub route: Route,
}

const UNKNOWN: &str = "unknown";
const NONE: &str = "none";
const DETECTION: &str = "windows-api";

fn server_release(build: u32) -> &'static str {
    match build {
        26100.. => "2025",
        20348.. => "2022",
        17763.. => "2019",
        14393.. => "2016",
        9600.. => "2012R2",
        9200.. => "2012",
        7601.. => "2008R2",
        _ => "",
    }
}

fn client_release(build: u32) -> &'static str {
    match build {
        22000.. => "11",
        10240.. => "10",
        9600.. => "8.1",
        9200.. => "8",
        7601.. => "7",
        _ => "",
    }
}

/// The rest of `text` after `prefix`, whatever the case of the ASCII letters.
fn after<'a>(text: &'a str, prefix: &str) -> Option<&'a str> {
    let (start, rest) = text.split_at_checked(prefix.len())?;
    start.eq_ignore_ascii_case(prefix).then_some(rest)
}

fn without_microsoft(name: &str) -> &str {
    after(name, "Microsoft ").unwrap_or(name)
}

impl Version {
    /// The label `_os_name`.
    fn family_name(&self) -> &'static str {
        if self.is_server {
            "Windows Server"
        } else {
            "Windows"
        }
    }

    /// What `ProductName` says after the name and number of the system, as `Datacenter`; else the id of the edition.
    fn edition(&self) -> &str {
        let named = after(without_microsoft(&self.product_name), self.family_name())
            .filter(|rest| rest.is_empty() || rest.starts_with(' '))
            .map(|rest| {
                rest.trim_start_matches(' ')
                    .trim_start_matches(|c: char| c.is_ascii_digit())
                    .trim_start_matches(['.', ' '])
            })
            .filter(|edition| !edition.is_empty());
        named.unwrap_or(&self.edition_id)
    }

    /// The label `_os_marketing_version`, as `11` or `2022`.
    fn marketing(&self) -> String {
        let of_name = self
            .is_server
            .then(|| after(without_microsoft(&self.product_name), "Windows Server "))
            .flatten()
            .map(|rest| {
                let end = rest.find(|c: char| !c.is_ascii_digit());
                rest.get(..end.unwrap_or(rest.len())).unwrap_or_default()
            })
            .filter(|digits| !digits.is_empty());
        let of_build = if self.is_server {
            server_release(self.build)
        } else {
            client_release(self.build)
        };
        of_name.unwrap_or(of_build).to_owned()
    }

    /// `NETDATA_HOST_OS_VERSION` and the id, as `Microsoft Windows 11 Home`.
    fn description(&self) -> String {
        if !self.product_name.is_empty() {
            let name = without_microsoft(&self.product_name);
            // Windows 11 still calls itself Windows 10 here
            let rest = after(name, "Windows 10")
                .or_else(|| after(name, "Windows 11"))
                .filter(|rest| rest.is_empty() || rest.starts_with(' '));
            return match rest {
                Some(rest) if !self.is_server && self.build >= 10240 => {
                    format!("Microsoft Windows {}{rest}", client_release(self.build))
                }
                _ => format!("Microsoft {name}"),
            };
        }
        if self.display_version.is_empty() {
            "Microsoft Windows".to_owned()
        } else if self.is_server {
            format!("Microsoft Windows Version {}", self.display_version)
        } else {
            let release = if self.build < 22000 { "10" } else { "11" };
            format!("Microsoft Windows Version {release}, Build {}", self.build)
        }
    }

    /// As `Windows-Server-2022-ServerDatacenter`.
    fn id_like(&self) -> String {
        let (base, release) = if self.is_server {
            ("Windows-Server", server_release(self.build))
        } else {
            ("Windows", client_release(self.build))
        };
        [base, release, &self.edition_id]
            .into_iter()
            .filter(|part| !part.is_empty())
            .collect::<Vec<_>>()
            .join("-")
    }
}

/// The hypervisor that a text of the firmware names.
fn hypervisor(text: &str) -> &'static str {
    const NAMES: [(&str, &str); 14] = [
        ("vmware", "vmware"),
        ("virtualbox", "oracle"),
        ("innotek", "oracle"),
        ("oracle corp", "oracle"),
        ("parallels", "parallels"),
        ("qemu", "qemu"),
        ("kvm", "kvm"),
        ("xen", "xen"),
        ("domu", "xen"),
        ("amazon", "amazon"),
        ("digitalocean", "digitalocean"),
        ("virtual machine", "microsoft"),
        ("hyper-v", "microsoft"),
        ("microsoft hv", "microsoft"),
    ];
    if text.is_empty() {
        return NONE;
    }
    let text = text.to_ascii_lowercase();
    NAMES
        .iter()
        .find(|(part, _)| text.contains(part))
        .map_or(UNKNOWN, |(_, name)| name)
}

impl Firmware {
    /// Whether any string says that the machine is virtual.
    fn is_virtual(&self) -> bool {
        const SIGNS: [&str; 18] = [
            "virt",
            "kvm",
            "vserver",
            "cloud",
            "hyper",
            "droplet",
            // with a space, to not match "Computer"
            "compute ",
            "hvm domu",
            "parallels",
            "(i440fx",
            "(q35",
            "openstack",
            "qemu",
            "vmware",
            "digitalocean",
            "oracle",
            "linode",
            "amazon ec2",
        ];
        let texts = [
            &self.product_name,
            &self.product_family,
            &self.vendor,
            &self.board_name,
        ];
        texts.iter().any(|text| {
            let text = text.to_ascii_lowercase();
            SIGNS.iter().any(|sign| text.contains(sign))
        })
    }

    /// The model and the manufacturer, if they name a hypervisor.
    fn named(&self) -> Option<&'static str> {
        [&self.product_name, &self.vendor]
            .into_iter()
            .filter(|text| !text.is_empty())
            .map(|text| hypervisor(text))
            .find(|name| *name != UNKNOWN)
    }

    /// For a machine that looks virtual: what its first string names.
    fn guessed(&self) -> Option<&'static str> {
        let first = [
            &self.product_name,
            &self.product_family,
            &self.vendor,
            &self.board_name,
        ]
        .into_iter()
        .find(|text| !text.is_empty());
        self.is_virtual()
            .then(|| first.map_or(UNKNOWN, |text| hypervisor(text)))
    }
}

/// The first answer that names something; else `unknown` when somebody saw a virtual machine.
fn virtualization(answers: [Option<&'static str>; 3]) -> &'static str {
    let mut named = answers.into_iter().flatten();
    let seen = answers.iter().any(Option::is_some);
    named
        .find(|name| *name != UNKNOWN)
        .unwrap_or(if seen { UNKNOWN } else { NONE })
}

impl Facts {
    /// The container, and how it was found.
    fn container(&self) -> (&'static str, &'static str) {
        if self.is_kubernetes {
            ("container", "kubernetes")
        } else if self.is_windows_container {
            ("windows-container", DETECTION)
        } else {
            (NONE, NONE)
        }
    }

    /// Writes all of the startup. The answer has the variables that C also gives its plugins.
    pub(crate) fn apply(&self, info: &mut SystemInfo) -> StartupAnswer {
        let mut set = |name: &str, value: &str| {
            info.set_by_name(name, value);
        };
        for name in [
            "NETDATA_INSTANCE_CLOUD_TYPE",
            "NETDATA_INSTANCE_CLOUD_INSTANCE_TYPE",
            "NETDATA_INSTANCE_CLOUD_INSTANCE_REGION",
        ] {
            set(name, UNKNOWN);
        }

        if let Some(cpus) = self.cpus {
            set("NETDATA_SYSTEM_CPU_LOGICAL_CPU_COUNT", &cpus.to_string());
        }
        set("NETDATA_SYSTEM_ARCHITECTURE", self.architecture);
        let frequency = self
            .cpu_mhz
            .filter(|mhz| *mhz > 0)
            .map(|mhz| (u64::from(mhz) * 1_000_000).to_string());
        set(
            "NETDATA_SYSTEM_CPU_FREQ",
            frequency.as_deref().unwrap_or(UNKNOWN),
        );
        set(
            "NETDATA_SYSTEM_CPU_MODEL",
            self.cpu_model.as_deref().unwrap_or(UNKNOWN),
        );

        let virt = virtualization([
            self.firmware.named(),
            self.firmware.guessed(),
            self.guest_tools,
        ]);
        let (container, container_detection) = self.container();
        let exported = [
            ("NETDATA_SYSTEM_VIRTUALIZATION", virt),
            ("NETDATA_SYSTEM_VIRT_DETECTION", DETECTION),
            ("NETDATA_SYSTEM_CONTAINER", container),
            ("NETDATA_SYSTEM_CONTAINER_DETECTION", container_detection),
        ];
        for (name, value) in exported {
            set(name, value);
        }

        let version = &self.version;
        let description = version.description();
        let id_like = version.id_like();
        let os = [
            ("NAME", "Microsoft Windows"),
            ("ID", &description),
            ("ID_LIKE", &id_like),
            ("VERSION", &description),
            ("VERSION_ID", &description),
            ("DETECTION", DETECTION),
        ];
        // in a container, what is seen is its system, and that of the host is not known
        let is_host = container == NONE;
        for (part, value) in os {
            let (host, contained) = if is_host {
                (value, NONE)
            } else {
                (UNKNOWN, value)
            };
            set(&format!("NETDATA_HOST_OS_{part}"), host);
            set(&format!("NETDATA_CONTAINER_OS_{part}"), contained);
        }
        if is_host {
            let build = match version.revision {
                Some(revision) if version.build > 0 => format!("{}.{revision}", version.build),
                _ => String::new(),
            };
            let marketing = version.marketing();
            let labels = [
                ("NAME", version.family_name()),
                ("VERSION", &marketing),
                ("RELEASE", &version.display_version),
                ("EDITION", version.edition()),
                ("BUILD", &build),
            ];
            for (part, value) in labels {
                if !value.is_empty() {
                    set(&format!("NETDATA_HOST_OS_LABEL_{part}"), value);
                }
            }
        }

        set("NETDATA_SYSTEM_KERNEL_NAME", "Windows");
        set(
            "NETDATA_SYSTEM_KERNEL_VERSION",
            &format!(
                "Windows {}.{}.{build} Build: {build}",
                version.major,
                version.minor,
                build = version.build
            ),
        );
        set("NETDATA_HOST_IS_K8S_NODE", "false");

        let ram = self.ram.map(|bytes| bytes.to_string());
        set(
            "NETDATA_SYSTEM_TOTAL_RAM",
            ram.as_deref().unwrap_or(UNKNOWN),
        );
        if let Some(disks) = self.disks {
            set("NETDATA_SYSTEM_TOTAL_DISK_SIZE", &disks.bytes.to_string());
        }
        if let Route::Through { interface, address } = &self.route {
            set("NETDATA_SYSTEM_DEFAULT_INTERFACE_NAME", interface);
            set("NETDATA_SYSTEM_DEFAULT_INTERFACE_IP", address);
            set("NETDATA_SYSTEM_DEFAULT_INTERFACE_DETECTION", "WINAPI");
        }

        StartupAnswer {
            applied: exported
                .map(|(name, value)| (name.to_owned(), value.to_owned()))
                .into(),
            discarded: 0,
        }
    }

    /// What is looked at again while the daemon runs. What Windows did not tell keeps its value.
    pub(crate) fn runtime(&self) -> RuntimeDetection {
        let mut found = RuntimeDetection::default();
        if let Some(cpus) = self.cpus {
            found.set(
                "NETDATA_SYSTEM_CPU_LOGICAL_CPU_COUNT",
                Some(&cpus.to_string()),
            );
        }
        if let Some(ram) = self.ram {
            found.set("NETDATA_SYSTEM_TOTAL_RAM", Some(&ram.to_string()));
        }
        // a sum of some disks is not the capacity of the host
        if let Some(disks) = self.disks.filter(|disks| disks.is_complete) {
            found.set(
                "NETDATA_SYSTEM_TOTAL_DISK_SIZE",
                Some(&disks.bytes.to_string()),
            );
        }
        let route = match &self.route {
            Route::Unknown => return found,
            Route::Absent => [None; 3],
            Route::Through { interface, address } => {
                [Some(interface.as_str()), Some(address), Some("WINAPI")]
            }
        };
        let names = ["NAME", "IP", "DETECTION"];
        for (part, value) in names.into_iter().zip(route) {
            found.set(&format!("NETDATA_SYSTEM_DEFAULT_INTERFACE_{part}"), value);
        }
        found
    }
}

/// The value of an attribute in a row of `TimezoneMapping.xml`.
fn attribute<'a>(row: &'a str, name: &str) -> Option<&'a str> {
    let (_, value) = row.split_once(&format!(" {name}=\""))?;
    value.split_once('"').map(|(value, _)| value)
}

/// The name of the zone database for a time zone of Windows (`Pacific Standard Time`) and a region (`US`), from the text
/// of `TimezoneMapping.xml`. The row of the region that is the default counts first, then another of the region, then that
/// of the world (`001`).
pub(crate) fn zone_of_windows<'a>(mapping: &'a str, zone: &str, region: &str) -> Option<&'a str> {
    let rank = |row: &str| {
        let of = attribute(row, "Region")?;
        if !region.is_empty() && of == region {
            let is_default = attribute(row, "Default") == Some("true");
            Some(if is_default { 3 } else { 2 })
        } else {
            (of == "001").then_some(1)
        }
    };
    let mut best = None;
    for row in mapping.lines() {
        if zone.is_empty() || attribute(row, "WinID") != Some(zone) {
            continue;
        }
        let (Some(rank), Some(name)) = (rank(row), attribute(row, "TZID")) else {
            continue;
        };
        if !name.is_empty() && best.is_none_or(|(known, _)| rank > known) {
            best = Some((rank, name));
        }
    }
    best.map(|(_, name)| name)
}

/// The abbreviation and offset of a zone for a machine whose clock leaves out summer time: those after the next change back.
pub(crate) fn without_summer_time(zone: &TimeZone, now: i64) -> Option<(String, i32)> {
    let now = Timestamp::from_second(now).ok()?;
    if !zone.to_offset_info(now).dst().is_dst() {
        return info_at(zone, now.as_second());
    }
    let back = zone.following(now).find(|next| !next.dst().is_dst())?;
    Some((back.abbreviation().to_string(), back.offset().seconds()))
}

#[cfg(test)]
mod tests;
