// SPDX-License-Identifier: GPL-3.0-or-later
//! The product name, vendor and type, from the hardware and cloud information.

use std::collections::HashSet;
use std::fs;
use std::path::Path;

use crate::hardware::{Dmi, HardwarePaths};
use crate::status::{Status, cut};

/// Each canonical vendor name with the spellings found in DMI.
const VENDORS: &[(&str, &[&str])] = &[
    ("KVM", &["QEMU"]),
    ("AMD", &["AMD Corporation", "Advanced Micro Devices, Inc."]),
    (
        "AMI",
        &[
            "AMI Corp.",
            "AMI Corporation",
            "American Megatrends",
            "American Megatrends Inc.",
            "American Megatrends International",
            "American Megatrends International, LLC.",
        ],
    ),
    ("AOpen", &["AOPEN", "AOPEN Inc."]),
    ("Apache", &["Apache Software Foundation"]),
    ("Apple", &["Apple Inc."]),
    ("ASRock", &["ASRock Industrial", "ASRockRack", "AsrockRack"]),
    (
        "ASUSTeK",
        &[
            "ASUS",
            "ASUSTeK COMPUTER INC.",
            "ASUSTeK COMPUTER INC. (Licensed from AMI)",
            "ASUSTeK Computer INC.",
            "ASUSTeK Computer Inc.",
            "ASUSTek Computer INC.",
        ],
    ),
    (
        "Besstar",
        &[
            "BESSTAR (HK) LIMITED",
            "BESSTAR TECH",
            "BESSTAR TECH LIMITED",
            "BESSTAR Tech",
        ],
    ),
    (
        "Chuwi",
        &["CHUWI", "CHUWI Innovation And Technology(ShenZhen)co.,Ltd"],
    ),
    ("Cisco", &["Cisco Systems Inc", "Cisco Systems, Inc."]),
    (
        "Dell",
        &["DELL", "Dell Computer Corporation", "Dell Inc.", "Dell EMC"],
    ),
    (
        "Fujitsu",
        &[
            "FUJITSU",
            "FUJITSU CLIENT COMPUTING LIMITED",
            "FUJITSU SIEMENS",
            "FUJITSU SIEMENS // Phoenix Technologies Ltd.",
            "FUJITSU // American Megatrends Inc.",
            "FUJITSU // American Megatrends International, LLC.",
            "FUJITSU // Insyde Software Corp.",
            "FUJITSU // Phoenix Technologies Ltd.",
        ],
    ),
    (
        "Gigabyte",
        &[
            "GIGABYTE",
            "Giga Computing",
            "Gigabyte Technology Co., Ltd.",
            "Gigabyte Tecohnology Co., Ltd.",
        ],
    ),
    ("Google", &["GOOGLE", "Google Inc"]),
    ("HC Tech", &["HC Technology.,Ltd."]),
    (
        "HP",
        &[
            "HP-Pavilion",
            "HPE",
            "Hewlett Packard Enterprise",
            "Hewlett-Packard",
        ],
    ),
    ("Huawei", &["HUAWEI", "Huawei Technologies Co., Ltd."]),
    ("IBM", &["IBM Corp."]),
    ("IceWhale", &["IceWhale Technology Co.,Ltd."]),
    ("Insyde", &["INSYDE", "INSYDE Corp.", "Insyde Corp."]),
    (
        "Intel",
        &[
            "INTEL",
            "INTEL Corporation",
            "Intel Corp.",
            "Intel Corporation",
            "Intel corporation",
            "Intel(R) Client Systems",
            "Intel(R) Corporation",
        ],
    ),
    ("Lenovo", &["LENOVO", "LNVO"]),
    ("Meigao", &["Shenzhen Meigao Electronic Equipment Co.,Ltd"]),
    (
        "Micro Computer",
        &[
            "Micro Computer (HK) Tech Limited",
            "Micro Computer(HK) Tech Limited",
        ],
    ),
    (
        "MSI",
        &[
            "MICRO-STAR INTERNATIONAL CO., LTD",
            "MICRO-STAR INTERNATIONAL CO.,LTD",
            "MSI",
            "Micro-Star International Co., Ltd",
            "Micro-Star International Co., Ltd.",
        ],
    ),
    ("Microsoft", &["MICROSOFT", "Microsoft Corporation"]),
    ("NVIDIA", &["nVIDIA"]),
    ("OpenStack", &["OPENSTACK", "OpenStack Foundation"]),
    (
        "Oracle",
        &["ORACLE CORPORATI", "Oracle Corporation", "innotek GmbH"],
    ),
    (
        "Phoenix",
        &[
            "Phoenix Technologies LTD",
            "Phoenix Technologies Ltd",
            "Phoenix Technologies Ltd.",
            "Phoenix Technologies, LTD",
        ],
    ),
    ("QNAP", &["QNAP Systems, Inc."]),
    (
        "Quanta",
        &[
            "QUANTA",
            "Quanta Cloud Technology Inc.",
            "Quanta Computer Inc",
            "Quanta Computer Inc.",
        ],
    ),
    ("Red Hat", &["RED HAT"]),
    ("Samsung", &["SAMSUNG ELECTRONICS CO., LTD."]),
    ("Sun", &["SUN MICROSYSTEMS"]),
    ("Supermicro", &["SuperMicro", "Supermicro Corporation"]),
    ("Synology", &["SYNOLOGY", "Synology Inc."]),
    (
        "Tyan",
        &[
            "TYAN",
            "TYAN Computer Corporation",
            "Tyan Computer Corporation",
            "$(TYAN_SYSTEM_MANUFACTURER)",
        ],
    ),
    ("VMware", &["VMware", "VMware, Inc."]),
    ("Xiaomi", &["XIAOMI"]),
    ("Zotac", &["ZOTAC", "Motherboard by ZOTAC"]),
];

/// `strcasestr()`: ASCII case is ignored.
fn contains(value: &str, needle: &str) -> bool {
    value
        .to_ascii_lowercase()
        .contains(&needle.to_ascii_lowercase())
}

fn any_contains(values: &[&str], needles: &[&str]) -> bool {
    values
        .iter()
        .any(|v| !v.is_empty() && needles.iter().any(|n| contains(v, n)))
}

fn hardware_contains(dmi: &Dmi, needles: &[&str]) -> bool {
    let values = [
        &dmi.product.id,
        &dmi.product.name,
        &dmi.product.family,
        &dmi.board.name,
        &dmi.sys.vendor,
    ];
    any_contains(&values.map(String::as_str), needles)
}

fn is_virtual_machine(dmi: &Dmi) -> bool {
    // "Compute " has a space so that it does not match "Computer"
    hardware_contains(
        dmi,
        &[
            "Virt",
            "KVM",
            "vServer",
            "Cloud",
            "Hyper",
            "Droplet",
            "Compute ",
            "HVM domU",
            "Parallels",
            "(i440FX",
            "(q35",
            "OpenStack",
            "QEMU",
            "VMWare",
            "DigitalOcean",
            "Oracle",
            "Linode",
            "Amazon EC2",
        ],
    )
}

fn is_workstation(ds: &Status) -> bool {
    let hw = &ds.hw;
    let mac = |v: &str| v.get(..3).is_some_and(|p| p.eq_ignore_ascii_case("Mac"));
    let apple = any_contains(
        &[&ds.product.vendor, &hw.sys.vendor, &hw.board.vendor],
        &["Apple"],
    ) || mac(&hw.product.id)
        || mac(&hw.product.name);
    if apple {
        any_contains(&[&hw.product.name], &["Mac Studio", "Mac Pro", "iMac Pro"])
    } else {
        hardware_contains(hw, &["workstation", "ThinkStation"])
    }
}

fn chassis_name(kind: &str) -> &'static str {
    // SMBIOS enclosure types
    match kind.parse::<u32>() {
        Ok(3 | 4 | 6 | 7 | 13 | 15 | 24 | 26) => "desktop",
        Ok(5 | 8..=12 | 14 | 16 | 30..=32) => "laptop",
        Ok(17 | 23 | 25 | 27..=29) => "server",
        Ok(33..=36) => "mini-pc",
        _ => "unknown",
    }
}

/// The entries of `dir` named `prefix` and a number.
fn numbered(dir: &Path, prefix: &str) -> impl Iterator<Item = fs::DirEntry> {
    fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(move |e| {
            e.file_name()
                .to_str()
                .and_then(|n| n.strip_prefix(prefix))
                .is_some_and(|n| n.starts_with(|c: char| c.is_ascii_digit()))
        })
}

/// ECC memory, an IPMI device or more than one CPU socket.
fn is_server_hardware(paths: &HardwarePaths) -> bool {
    if paths.dev.join("ipmi0").exists() {
        return true;
    }
    let Some(sys) = paths.sys.first() else {
        return false;
    };
    if numbered(&sys.join("devices/system/edac/mc"), "mc")
        .any(|e| e.path().join("ce_count").exists())
    {
        return true;
    }
    let sockets: HashSet<String> = numbered(&sys.join("devices/system/cpu"), "cpu")
        .filter_map(|cpu| fs::read_to_string(cpu.path().join("topology/physical_package_id")).ok())
        .collect();
    sockets.len() > 1
}

/// The first value that is not empty.
fn first<'a>(values: &[&'a str]) -> Option<&'a str> {
    values.iter().copied().find(|v| !v.is_empty())
}

fn vendor_of(ds: &Status) -> (String, Option<&'static str>) {
    let hw = &ds.hw;
    let found = first(&[
        &hw.sys.vendor,
        &hw.board.vendor,
        &hw.chassis.vendor,
        &hw.bios.vendor,
    ]);
    let (vendor, forced) = match found {
        Some(vendor) => (vendor, None),
        None => {
            let (name, board) = (&hw.product.name, &hw.board.name);
            let has = |n| contains(name, n);
            if contains(&hw.product.id, "VirtualMac")
                || has("VirtualMac")
                || (contains(board, "Apple") && contains(board, "Virtual"))
            {
                ("Apple", Some("vm"))
            } else if has("NVIDIA") && has("Kit") {
                ("NVIDIA", Some("mini-pc"))
            } else if has("Raspberry") {
                ("Raspberry", Some("mini-pc"))
            } else if has("ODROID") {
                ("Odroid", Some("mini-pc"))
            } else if has("BananaPi") || has("Banana Pi") {
                ("BananaPi", Some("mini-pc"))
            } else if has("OrangePi") || has("Orange Pi") {
                ("OrangePi", Some("mini-pc"))
            } else {
                ("unknown", None)
            }
        }
    };
    let canonical = VENDORS
        .iter()
        .find(|(_, spellings)| spellings.iter().any(|s| vendor.eq_ignore_ascii_case(s)))
        .map_or(vendor, |(name, _)| name);
    (canonical.to_owned(), forced)
}

/// The product family, the product name and the board name, without repetitions.
fn name_of(hw: &Dmi) -> String {
    let (family, product, board) = (&hw.product.family, &hw.product.name, &hw.board.name);
    let mut out = family.clone();
    // a name that differs from the identifier says enough without the board
    let enriched = !hw.product.id.is_empty() && !product.is_empty() && hw.product.id != *product;

    let mut add = |part: &str, repeats_all: bool| {
        if part.is_empty() || contains(&out, part) {
            return;
        }
        if repeats_all {
            out.clear();
        } else if !out.is_empty() {
            out.push_str(" / ");
        }
        out.push_str(part);
    };
    add(product, family.is_empty() || contains(product, family));
    if !enriched {
        let includes_family = family.is_empty() || contains(board, family);
        let includes_product = product.is_empty() || contains(board, product);
        add(board, includes_family && includes_product);
    }

    if out.is_empty() {
        "unknown".to_owned()
    } else {
        cut(&out, 95).to_owned()
    }
}

/// Fills [`Status::product`] from the hardware, virtualization and cloud fields.
pub(crate) fn product_name_vendor_type(ds: &mut Status, paths: &HardwarePaths) {
    let known = |v: &str| !v.is_empty() && !v.eq_ignore_ascii_case("unknown");

    let (vendor, mut forced) = if known(&ds.host.cloud_provider) {
        (ds.host.cloud_provider.clone(), None)
    } else {
        vendor_of(ds)
    };
    if forced.is_none()
        && any_contains(&[&vendor], &["Raspberry", "BananaPi", "OrangePi", "ODROID"])
    {
        forced = Some("mini-pc");
    }
    ds.product.vendor = vendor;
    let hw = &ds.hw;
    ds.product.id = first(&[&hw.product.id, &hw.product.name])
        .unwrap_or_default()
        .to_owned();
    ds.product.name = if known(&ds.host.cloud_instance) {
        ds.host.cloud_instance.clone()
    } else {
        name_of(hw)
    };

    let chassis = chassis_name(&hw.chassis.kind);
    let virtualization = &ds.host.virtualization;
    let server_line = [
        "Server",
        "PowerEdge",
        "ProLiant",
        "ThinkSystem",
        "PRIMERGY",
        "System x",
        "BladeCenter",
        "RackStation",
    ];
    let kind = if known(virtualization) && !virtualization.eq_ignore_ascii_case("none") {
        "vm"
    } else if let Some(forced) = forced {
        forced
    } else if is_virtual_machine(hw) {
        "vm"
    } else if chassis == "server" || hardware_contains(hw, &server_line) {
        "server"
    } else if is_workstation(ds)
        && chassis != "laptop"
        && !hardware_contains(hw, &["MacBook", "notebook", "laptop"])
    {
        "workstation"
    } else if is_server_hardware(paths) {
        "server"
    } else {
        chassis
    };
    ds.product.kind = kind.to_owned();
}
