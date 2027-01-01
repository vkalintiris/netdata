// SPDX-License-Identifier: GPL-3.0-or-later
//! The cases of the unit tests of the C daemon for Windows, and what is said of whole machines.

use super::*;
use crate::info::SystemField as F;

fn version(product: &str, display: &str, edition: &str, build: u32, is_server: bool) -> Version {
    Version {
        product_name: product.into(),
        display_version: display.into(),
        edition_id: edition.into(),
        build,
        is_server,
        ..Version::default()
    }
}

#[test]
fn labels_of_a_version() {
    // product, display, edition, build, server => name, marketing, edition
    let cases = [
        (
            "Windows Server 2022 Datacenter",
            "ServerDatacenter",
            20348,
            true,
            "Windows Server",
            "2022",
            "Datacenter",
        ),
        (
            "Windows 10 Home",
            "Core",
            26100,
            false,
            "Windows",
            "11",
            "Home",
        ),
        (
            "Windows 10 Home",
            "Core",
            19045,
            false,
            "Windows",
            "10",
            "Home",
        ),
        (
            "Microsoft Windows Server 2022 Datacenter: Azure Edition",
            "ServerDatacenter",
            20348,
            true,
            "Windows Server",
            "2022",
            "Datacenter: Azure Edition",
        ),
        (
            "",
            "Professional",
            26100,
            false,
            "Windows",
            "11",
            "Professional",
        ),
        (
            "",
            "ServerDatacenter",
            25000,
            true,
            "Windows Server",
            "2022",
            "ServerDatacenter",
        ),
        (
            "",
            "ServerDatacenter",
            26100,
            true,
            "Windows Server",
            "2025",
            "ServerDatacenter",
        ),
    ];
    for (product, edition_id, build, server, name, marketing, edition) in cases {
        let found = version(product, "", edition_id, build, server);
        assert_eq!(
            (
                found.family_name(),
                found.marketing().as_str(),
                found.edition()
            ),
            (name, marketing, edition),
            "{product} {build}"
        );
    }
}

#[test]
fn the_description_and_the_ids() {
    let description =
        |product, build, server| version(product, "", "", build, server).description();
    assert_eq!(
        description("Windows 10 Home", 19045, false),
        "Microsoft Windows 10 Home"
    );
    assert_eq!(
        description("Windows 10 Home", 26100, false),
        "Microsoft Windows 11 Home"
    );
    assert_eq!(
        description("Windows Server 2022 Datacenter", 20348, true),
        "Microsoft Windows Server 2022 Datacenter"
    );
    assert_eq!(description("", 26100, false), "Microsoft Windows");
    assert_eq!(
        version("", "24H2", "", 26100, false).description(),
        "Microsoft Windows Version 11, Build 26100"
    );
    assert_eq!(
        version("", "21H2", "", 20348, true).description(),
        "Microsoft Windows Version 21H2"
    );

    let id_like = |build, edition, server| version("", "", edition, build, server).id_like();
    assert_eq!(
        id_like(25000, "ServerDatacenter", true),
        "Windows-Server-2022-ServerDatacenter"
    );
    assert_eq!(
        id_like(26100, "ServerDatacenter", true),
        "Windows-Server-2025-ServerDatacenter"
    );
    assert_eq!(
        id_like(9600, "ServerDatacenter", true),
        "Windows-Server-2012R2-ServerDatacenter"
    );
    assert_eq!(id_like(26100, "Core", false), "Windows-11-Core");
    assert_eq!(id_like(19045, "", false), "Windows-10");
}

#[test]
fn hypervisors_by_their_names() {
    for (text, expected) in [
        ("VMware Virtual Platform", "vmware"),
        ("VMware7,1", "vmware"),
        ("VirtualBox", "oracle"),
        ("innotek GmbH VirtualBox", "oracle"),
        ("Oracle Corporation VirtualBox", "oracle"),
        ("Parallels Software International", "parallels"),
        ("QEMU Standard PC (i440FX + PIIX, 1995)", "qemu"),
        ("KVM", "kvm"),
        ("Standard PC (i440FX + PIIX, 1995)", "unknown"),
        ("HVM domU", "xen"),
        ("amazon ec2", "amazon"),
        ("DigitalOcean Droplet", "digitalocean"),
        ("Microsoft Hv", "microsoft"),
        ("Virtual Machine", "microsoft"),
        ("Hyper-V", "microsoft"),
        ("Microsoft Corporation", "unknown"),
        ("HP ProLiant DL380 Gen10", "unknown"),
        ("OpenStack", "unknown"),
        ("", "none"),
    ] {
        assert_eq!(hypervisor(text), expected, "{text}");
    }
}

#[test]
fn the_first_answer_that_names_something_counts() {
    let cases = [
        ([Some("vmware"), Some("unknown"), Some("oracle")], "vmware"),
        ([None, Some("unknown"), Some("vmware")], "vmware"),
        ([None, Some("unknown"), None], "unknown"),
        ([None, Some("kvm"), Some("vmware")], "kvm"),
        ([None, None, Some("parallels")], "parallels"),
        ([None, None, None], "none"),
    ];
    for (answers, expected) in cases {
        assert_eq!(virtualization(answers), expected, "{answers:?}");
    }
}

fn server_in_qemu() -> Facts {
    Facts {
        version: Version {
            revision: Some(2582),
            major: 10,
            ..version(
                "Windows Server 2022 Datacenter",
                "21H2",
                "ServerDatacenter",
                20348,
                true,
            )
        },
        firmware: Firmware {
            product_name: "Standard PC (Q35 + ICH9, 2009)".into(),
            vendor: "QEMU".into(),
            ..Firmware::default()
        },
        architecture: "x86_64",
        cpus: Some(4),
        cpu_mhz: Some(2400),
        cpu_model: Some("A Processor".into()),
        ram: Some(8 << 30),
        disks: Some(Disks {
            bytes: 64_000_000_000,
            is_complete: true,
        }),
        route: Route::Through {
            interface: "Ethernet".into(),
            address: "192.0.2.5".into(),
        },
        ..Facts::default()
    }
}

#[test]
fn what_is_said_of_a_server() {
    let mut info = SystemInfo::default();
    let answer = server_in_qemu().apply(&mut info);
    assert_eq!(answer.discarded, 0);
    assert_eq!(
        answer.applied,
        [
            ("NETDATA_SYSTEM_VIRTUALIZATION", "qemu"),
            ("NETDATA_SYSTEM_VIRT_DETECTION", "windows-api"),
            ("NETDATA_SYSTEM_CONTAINER", "none"),
            ("NETDATA_SYSTEM_CONTAINER_DETECTION", "none"),
        ]
        .map(|(name, value)| (name.to_owned(), value.to_owned()))
    );

    let mut labels = Vec::new();
    info.to_labels(|name, value| labels.push(format!("{name}={value}")));
    let expected = "\
_cloud_provider_type=unknown
_cloud_instance_type=unknown
_cloud_instance_region=unknown
_os_version=Microsoft Windows Server 2022 Datacenter
_os_name=Windows Server
_os_marketing_version=2022
_os_release=21H2
_os_edition=Datacenter
_os_build=20348.2582
_system_cores=4
_system_cpu_freq=2400000000
_system_cpu_model=A Processor
_system_ram_total=8589934592
_system_disk_space=64000000000
_kernel_version=Windows 10.0.20348 Build: 20348
_architecture=x86_64
_virtualization=qemu
_virt_detection=windows-api
_container=none
_container_detection=none
_is_k8s_node=false
_net_default_iface=Ethernet
_net_default_iface_ip=192.0.2.5
_net_default_iface_detection=WINAPI";
    assert_eq!(labels, expected.lines().collect::<Vec<_>>());
    assert_eq!(info.get(F::HostOsName), Some("Microsoft Windows"));
    assert_eq!(
        info.get(F::HostOsIdLike),
        Some("Windows-Server-2022-ServerDatacenter")
    );
    assert_eq!(info.get(F::ContainerOsName), Some("none"));
}

#[test]
fn in_a_container_the_system_of_the_host_is_not_known() {
    let mut info = SystemInfo::default();
    let facts = Facts {
        is_windows_container: true,
        ..server_in_qemu()
    };
    facts.apply(&mut info);
    assert_eq!(info.get(F::Container), Some("windows-container"));
    assert_eq!(info.get(F::HostOsName), Some("unknown"));
    assert_eq!(
        info.get(F::ContainerOsVersion),
        Some("Microsoft Windows Server 2022 Datacenter")
    );
    assert_eq!(info.get(F::HostOsLabelEdition), None);

    let facts = Facts {
        is_kubernetes: true,
        ..facts
    };
    assert_eq!(facts.container(), ("container", "kubernetes"));
}

#[test]
fn what_was_not_told_keeps_its_value() {
    let mut info = SystemInfo::default();
    server_in_qemu().apply(&mut info);
    let before = info.clone();

    let silent = Facts {
        disks: Some(Disks {
            bytes: 1,
            is_complete: false,
        }),
        ..Facts::default()
    };
    assert!(!info.update(&silent.runtime()));
    assert_eq!(info, before);

    // a route that is gone is gone
    let offline = Facts {
        route: Route::Absent,
        cpus: Some(8),
        ..Facts::default()
    };
    assert!(info.update(&offline.runtime()));
    assert_eq!(info.get(F::HostCores), Some("8"));
    assert_eq!(info.get(F::NetworkDefaultIface), None);
    assert_eq!(info.get(F::HostRamTotal), Some("8589934592"));
}

// the cases of timezone_windows_mapping_unittest()
#[test]
fn zones_of_windows_by_region() {
    const PST: &str = "Pacific Standard Time";
    let row = |name: &str, region: &str, default: &str| {
        format!("  <MapTZ TZID=\"{name}\" WinID=\"{PST}\" Region=\"{region}\"{default} />\r\n")
    };
    let mapping = [
        "\u{feff}<TimeZoneMapping>\r\n".to_owned(),
        row("Etc/GMT+8", "001", " Default=\"true\""),
        row("America/Vancouver", "CA", ""),
        row("PST8PDT", "US", ""),
        row("America/Los_Angeles", "US", " Default=\"true\""),
        "  <MapTZ TZID=\"Etc/UTC\" WinID=\"UTC\" Region=\"001\" />\r\n".to_owned(),
    ]
    .concat();
    for (zone, region, expected) in [
        (PST, "US", Some("America/Los_Angeles")),
        (PST, "CA", Some("America/Vancouver")),
        (PST, "GR", Some("Etc/GMT+8")),
        (PST, "", Some("Etc/GMT+8")),
        ("UTC", "US", Some("Etc/UTC")),
        ("Nowhere Standard Time", "US", None),
        ("", "US", None),
    ] {
        assert_eq!(
            zone_of_windows(&mapping, zone, region),
            expected,
            "{zone} {region}"
        );
    }
    for broken in [
        "<MapTZ TZID=\"UTC\" WinID=\"Coordinated\" Region=\"001\" />",
        "<MapTZ WinID=\"UTC\" Region=\"001\" TZID=\"Europe/Athens",
        "<MapTZ TZID=\"Europe/Athens\" WinID=\"UTC\" />",
    ] {
        assert_eq!(zone_of_windows(broken, "UTC", ""), None, "{broken}");
    }
}

#[test]
fn a_clock_without_summer_time() {
    let zone = TimeZone::posix("PST8PDT,M3.2.0,M11.1.0").unwrap();
    // July and December of 2026
    for now in [1_783_000_000, 1_797_000_000] {
        let standard = Some(("PST".to_owned(), -8 * 3600));
        assert_eq!(without_summer_time(&zone, now), standard);
    }
}
