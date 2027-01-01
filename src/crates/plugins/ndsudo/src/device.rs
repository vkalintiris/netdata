// SPDX-License-Identifier: GPL-3.0-or-later
//! Which devices `smartctl` and `nvme` may be pointed at, and as what `smartctl` may treat them.
//!
//! All rules here are lists of what is known; everything else is refused. The names follow smartctl(8) of
//! smartmontools 7.5, and cover what `smartctl --scan` and `--scan-open` print and the collector sends back.
//!
//! This runs while root is laid down, and a refusal never says why: whether a path exists is none of its business.

use std::fs;
use std::ops::RangeInclusive;
use std::os::unix::fs::{FileTypeExt, MetadataExt};
use std::path::Path;

use crate::platform;

/// `/dev/nvme0`, `/dev/nvme0n1`.
pub fn is_nvme(path: &str) -> bool {
    let names = ["nvme#", "nvme#n#"];
    name_in_dev(path).is_some_and(|name| names.iter().any(|pattern| matches(pattern, name)))
}

/// A device of a disk or of a controller: one with a name that the system gives only to these, or, by any other name
/// such as those in `/dev/disk/by-id`, a block device.
///
/// Known names are not looked up. Some of them, such as `/dev/bus/0`, exist only for `smartctl`.
pub fn is_disk_or_controller(path: &str) -> bool {
    name_in_dev(path).is_some_and(|name| {
        let mut known = platform::DISKS_AND_CONTROLLERS.iter();
        known.any(|pattern| matches(pattern, name)) || is_block_device(name)
    })
}

/// A path to a device in the registry of IOKit (macOS): `IOService:/AppleARMPE/arm-io@10F00000/.../NS_01@1`. Nothing in
/// the filesystem is named by it, so there is nothing more to check than what it is made of. The characters are those
/// of all values, and [`REGISTRY_CHARACTERS`].
pub fn is_in_registry(path: &str) -> bool {
    /// As in C: the kernel takes paths with up to 512 bytes, the zero byte at the end included.
    const LONGEST: usize = 511;
    starts_in_registry(path) && path.len() <= LONGEST
}

pub fn starts_in_registry(path: &str) -> bool {
    platform::DEVICE_REGISTRY.is_some_and(|start| path.starts_with(start))
}

/// What the names of devices have there besides the characters of all values.
pub const REGISTRY_CHARACTERS: &[u8] = b"@()";

/// The part after `/dev/`, if the path leads there without a detour.
fn name_in_dev(path: &str) -> Option<&str> {
    let name = path.strip_prefix("/dev/")?;
    let is_plain = |part: &str| !matches!(part, "" | "." | "..");
    name.split('/').all(is_plain).then_some(name)
}

/// Whether the whole of `name` follows `pattern`, in which `#` stands for a number and `@` for small letters.
fn matches(pattern: &str, name: &str) -> bool {
    let mut rest = name;
    for expected in pattern.chars() {
        let after = match expected {
            '#' => rest.trim_start_matches(|c: char| c.is_ascii_digit()),
            '@' => rest.trim_start_matches(|c: char| c.is_ascii_lowercase()),
            _ => rest.strip_prefix(expected).unwrap_or(rest),
        };
        if after.len() == rest.len() {
            return false;
        }
        rest = after;
    }
    rest.is_empty()
}

/// The directories on the way must be real ones that only root may change. The last part may be a link.
fn is_block_device(name: &str) -> bool {
    let path = Path::new("/dev").join(name);
    let only_root_can_change = |directory: &Path| {
        fs::symlink_metadata(directory)
            .is_ok_and(|status| status.is_dir() && status.uid() == 0 && status.mode() & 0o022 == 0)
    };
    path.ancestors().skip(1).all(only_root_can_change)
        && fs::metadata(&path).is_ok_and(|status| status.file_type().is_block_device())
}

/// A type for `smartctl --device` with its parameters, as listed here. smartctl(8) has more types and parameters; a new
/// one belongs here only if reading a disk by it changes nothing.
pub fn is_smartctl_type(text: &str) -> bool {
    // `sat+megaraid,0`: a disk behind a controller, and how to speak with it.
    match text.split_once('+') {
        Some((how, controller)) => {
            (how == "scsi" || is_sat(how)) && is_behind_controller(controller)
        }
        None => {
            is_sat(text)
                || is_direct(text)
                || is_behind_controller(text)
                || platform::OWN_SMARTCTL_TYPES.contains(&text)
        }
    }
}

fn is_sat(text: &str) -> bool {
    let size = text
        .strip_prefix("sat,auto")
        .or_else(|| text.strip_prefix("sat"));
    matches!(size, Some("" | ",0" | ",12" | ",16"))
}

/// The types of disks that the system sees by themselves.
fn is_direct(text: &str) -> bool {
    match text.split(',').collect::<Vec<_>>().as_slice() {
        ["auto" | "ata" | "scsi" | "nvme"] => true,
        ["nvme", namespace] => is_namespace(namespace),
        ["usbcypress" | "usbprolific" | "usbsunplus" | "usbsunplus/sat" | "usbjmicron"] => true,
        ["usbjmicron", "p"] => true,
        ["usbjmicron" | "usbasm1352r", port] | ["usbjmicron", "p", port] => is_in(0..=1, port),
        ["sntasmedia" | "sntjmicron" | "sntrealtek"] => true,
        ["sntasmedia/sat" | "sntjmicron/sat" | "sntrealtek/sat"] => true,
        ["sntjmicron", namespace] => {
            is_namespace(namespace.strip_suffix("/sat").unwrap_or(namespace))
        }
        _ => false,
    }
}

/// The types of disks that only their controller sees, with their place there.
fn is_behind_controller(text: &str) -> bool {
    match text.split(',').collect::<Vec<_>>().as_slice() {
        // Up to what the driver can say: `smartctl --scan` prints numbers above the 127 of the manual.
        ["megaraid", disk] => is_in(0..=0xffff, disk),
        ["3ware" | "cciss", disk] => is_in(0..=127, disk),
        ["areca", place] => is_in(1..=128, place) || are_in(&[1..=128, 1..=8], place),
        ["hpt", place] => {
            are_in(&[1..=8, 1..=128], place) || are_in(&[1..=8, 1..=128, 1..=15], place)
        }
        ["aacraid", host, lun, id] => [host, lun, id].iter().all(|part| is_in(0..=255, part)),
        ["sssraid", enclosure, slot] => is_in(0..=8, enclosure) && is_in(0..=128, slot),
        _ => false,
    }
}

/// Whether `text` is a list of numbers, separated by `/`, one in each of the ranges.
fn are_in(ranges: &[RangeInclusive<u32>], text: &str) -> bool {
    let numbers: Vec<_> = text.split('/').collect();
    let mut pairs = ranges.iter().zip(&numbers);
    ranges.len() == numbers.len() && pairs.all(|(range, number)| is_in(range.clone(), number))
}

/// Whether `text` is a decimal number in the range, of digits only.
pub fn is_in(range: RangeInclusive<u32>, text: &str) -> bool {
    text.bytes().all(|byte| byte.is_ascii_digit())
        && text.parse().is_ok_and(|number| range.contains(&number))
}

/// `0x` and up to eight hexadecimal digits.
fn is_namespace(text: &str) -> bool {
    text.strip_prefix("0x").is_some_and(|digits| {
        (1..=8).contains(&digits.len()) && digits.bytes().all(|byte| byte.is_ascii_hexdigit())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_of_nvme() {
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
    fn names_of_disks_and_controllers() {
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
    fn types_of_smartctl() {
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
}
