// SPDX-License-Identifier: GPL-3.0-or-later
//! Which names and types of devices are accepted.

use super::*;

#[test]
fn only_names_of_nvme_devices_are_taken_for_nvme() {
    for name in [
        "/dev/nvme0",
        "/dev/nvme10",
        "/dev/nvme0n1",
        "/dev/nvme12n34",
    ] {
        assert!(is_nvme(name), "{name}");
    }
    for name in [
        "",
        "nvme0",
        "/dev/",
        "/dev/nvme",
        "/dev/nvmen1",
        "/dev/nvme0n",
        "/dev/nvme0n1p1",
        "/dev/nvme0/",
        "/dev/nvme0 ",
        "/dev//nvme0",
        "/dev/./nvme0",
        "/dev/disk/../nvme0",
        "/dev/nvme-fabrics",
        "/dev/sda",
        "/tmp/nvme0",
    ] {
        assert!(!is_nvme(name), "{name}");
    }
}

#[test]
fn only_names_of_disks_and_controllers_are_accepted() {
    #[cfg(target_os = "linux")]
    let known = [
        "/dev/sda",
        "/dev/sdab",
        "/dev/hdc",
        "/dev/sg12",
        "/dev/nvme0",
        "/dev/nvme0n1",
        "/dev/bus/0",
        "/dev/twa0",
        "/dev/twe15",
        "/dev/twl1",
        "/dev/cciss/c0d0",
        "/dev/bsg/sssraid0",
        "/dev/bsg/0:0:1:0",
    ];
    #[cfg(target_os = "freebsd")]
    let known = [
        "/dev/ada0",
        "/dev/da12",
        "/dev/pass3",
        "/dev/nvme0",
        "/dev/nvme0ns1",
        "/dev/nda0",
        "/dev/nvd0",
        "/dev/twa0",
        "/dev/tws1",
        "/dev/arcmsr1",
        "/dev/ciss0",
        "/dev/mfi0",
        "/dev/mfid0",
        "/dev/mrsas0",
        "/dev/hptrr",
        "/dev/hptmv6",
    ];
    #[cfg(target_os = "macos")]
    let known = ["/dev/disk0", "/dev/disk12", "/dev/rdisk0"];
    for name in known {
        assert!(is_disk_or_controller(name), "{name}");
    }
    for name in [
        "",
        "sda",
        "/dev",
        "/dev/",
        "/dev//sda",
        "/dev/../dev/sda",
        "/dev/shm/../sda",
        "/dev/bus/",
        "/dev/bus/0/1",
        "/dev/null",
        "/dev/stdin",
        "/dev/fd/0",
        "/dev/no-such-device",
        "/dev/disk/by-id",
        "/etc/passwd",
    ] {
        assert!(!is_disk_or_controller(name), "{name}");
    }
}

#[test]
fn paths_in_the_registry_are_only_for_macos_and_have_an_end() {
    let path = "IOService:/AppleARMPE/arm-io@10F00000/RTBuddy(ANS2)/NS_01@1";
    assert_eq!(is_in_registry(path), cfg!(target_os = "macos"));
    let of_length = |length: usize| format!("{:A<length$}", "IOService:/");
    assert_eq!(is_in_registry(&of_length(511)), cfg!(target_os = "macos"));
    for bad in [
        of_length(512).as_str(),
        "",
        "IOService:",
        "IODeviceTree:/arm-io",
        " IOService:/x",
        "/dev/IOService:/x",
    ] {
        assert!(!is_in_registry(bad), "{bad}");
    }
}

#[test]
fn block_devices_go_by_any_name_that_root_gave() {
    assert!(!is_block_device("null"));
    // What the machine of the test has; there may be none.
    for directory in ["disk/by-id", "disk/by-uuid", "mapper"] {
        for entry in fs::read_dir(Path::new("/dev").join(directory))
            .into_iter()
            .flatten()
        {
            let entry = entry.expect("an entry").file_name();
            let name = format!("{directory}/{}", entry.to_str().expect("text"));
            let is_block = fs::metadata(Path::new("/dev").join(&name))
                .is_ok_and(|status| status.file_type().is_block_device());
            assert_eq!(is_block_device(&name), is_block, "{name}");
        }
    }
}

#[test]
fn only_known_types_of_smartctl_are_accepted() {
    for known in [
        "auto",
        "ata",
        "scsi",
        "sat",
        "sat,auto",
        "sat,0",
        "sat,12",
        "sat,16",
        "sat,auto,12",
        "nvme",
        "nvme,0x1",
        "nvme,0xffffffff",
        "usbcypress",
        "usbprolific",
        "usbsunplus",
        "usbjmicron",
        "usbjmicron,p",
        "usbjmicron,1",
        "usbjmicron,p,0",
        "usbasm1352r,0",
        "sntasmedia",
        "sntasmedia/sat",
        "sntjmicron",
        "sntjmicron,0x1",
        "sntjmicron,0x1/sat",
        "sntrealtek",
        "sntrealtek/sat",
        "megaraid,0",
        "megaraid,252",
        "sat+megaraid,8",
        "scsi+megaraid,8",
        "sat,auto+megaraid,8",
        "3ware,127",
        "cciss,0",
        "sat+cciss,3",
        "scsi+cciss,3",
        "areca,2",
        "areca,3/2",
        "hpt,1/3",
        "hpt,1/2/3",
        "aacraid,0,0,2",
        "sat+aacraid,1,0,4",
        "sssraid,0,1",
        "sat+sssraid,0,1",
    ] {
        assert!(is_smartctl_type(known), "{known}");
    }
    assert_eq!(is_smartctl_type("atacam"), cfg!(target_os = "freebsd"));
    for unknown in [
        "",
        "x",
        "test",
        "SAT",
        "sat ",
        " sat",
        "sat,",
        "sat,1",
        "sat,16,auto",
        "sat+",
        "sat+sat",
        "sat+scsi",
        "sat,auto+usbjmicron",
        "+megaraid,0",
        "sat+megaraid,0+x",
        "ata,1",
        "scsi,1",
        "auto,1",
        "nvme,",
        "nvme,1",
        "nvme,0x",
        "nvme,0x123456789",
        "nvme,0xg",
        "nvme+sat",
        "usb",
        "usbcypress,0x24",
        "usbjmicron,x",
        "usbjmicron,2",
        "usbjmicron,p,x",
        "usbasm1352r",
        "usbasm1352r,2",
        "snt",
        "sntasmedia/x",
        "sntasmedia,0x1",
        "megaraid",
        "megaraid,",
        "megaraid,-1",
        "megaraid,65536",
        "megaraid,1,2",
        "megaraid,99999999999",
        "3ware,128",
        "cciss,128",
        "cciss,0,force",
        "areca,0",
        "areca,129",
        "areca,1/9",
        "areca,1/2/3",
        "hpt,1",
        "hpt,0/1",
        "hpt,1/2/3/4",
        "aacraid,0,0",
        "aacraid,0,0,0,0",
        "sssraid,9,0",
        "sssraid,0,129",
        "sssraid,0",
        "marvell",
        "marvell,force",
        "intelliprop,0",
        "intelliprop,0+sat",
        "jmb39x,0",
        "jmb39x-q,3",
        "jms56x,0",
        "sat+jmb39x,0",
        "jms56x,0+sat",
    ] {
        assert!(!is_smartctl_type(unknown), "{unknown}");
    }
}

#[test]
fn numbers_are_digits_in_a_range() {
    assert!(is_in(900..=2500, "900") && is_in(900..=2500, "2500"));
    for bad in [
        "",
        "899",
        "2501",
        "1e3",
        "900.",
        "900 ",
        "+900",
        "-900",
        "4294968196",
    ] {
        assert!(!is_in(900..=2500, bad), "{bad}");
    }
}
