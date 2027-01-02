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
mod tests;
