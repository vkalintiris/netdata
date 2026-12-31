// SPDX-License-Identifier: GPL-3.0-or-later
//! Disks and mounted file systems.

use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;
use std::path::PathBuf;
use std::{io, ptr};

use super::sysctl::{self, kernel_structures};

/// The layout of the list below: `DEVSTAT_VERSION`, the same in releases 14 and 15.
const VERSION: u64 = 6;

#[repr(C)]
#[derive(Clone, Copy)]
struct Bintime {
    sec: i64,
    /// In 2^-64 of a second.
    frac: u64,
}

impl Bintime {
    fn microseconds(self) -> u64 {
        let seconds = u64::try_from(self.sec).unwrap_or(0);
        // below a million, so it fits
        let rest = ((u128::from(self.frac) * 1_000_000) >> 64) as u64;
        seconds.wrapping_mul(1_000_000).wrapping_add(rest)
    }
}

/// `struct devstat`. The one of the `libc` crate has Rust enums for fields whose values the kernel combines, as the type
/// of a device, so bytes of the kernel cannot be read into it.
#[repr(C)]
#[derive(Clone, Copy)]
struct Devstat {
    sequence0: u32,
    allocated: i32,
    start_count: u32,
    end_count: u32,
    busy_from: Bintime,
    dev_links: usize,
    device_number: u32,
    device_name: [u8; 16],
    unit_number: i32,
    bytes: [u64; 4],
    operations: [u64; 4],
    duration: [Bintime; 4],
    busy_time: Bintime,
    creation_time: Bintime,
    block_size: u32,
    tag_types: [u64; 3],
    flags: u32,
    device_type: u32,
    priority: u32,
    id: usize,
    sequence1: u32,
}

const _: () = assert!(size_of::<Devstat>() == 288);

kernel_structures!(Devstat);

/// What a counter of a device is about, as the index into its arrays.
pub const NO_DATA: usize = 0;
pub const READ: usize = 1;
pub const WRITE: usize = 2;
pub const FREE: usize = 3;

/// The statistics of one device, counted since it was made.
#[derive(Clone, Debug, Default)]
pub struct Device {
    /// The name with the unit, as `da0`.
    pub name: String,
    /// No other device had it since the system started.
    pub number: u32,
    /// Flags of `devstat_type_flags`.
    pub device_type: u32,
    /// Operations that have started and not ended.
    pub queued: u32,
    pub bytes: [u64; 4],
    pub operations: [u64; 4],
    /// The sum of the times that operations took.
    pub duration_us: [u64; 4],
    /// The time with at least one operation, added when one ends.
    pub busy_us: u64,
}

impl Device {
    fn new(stat: &Devstat) -> Self {
        let name = stat
            .device_name
            .split(|b| *b == 0)
            .next()
            .unwrap_or_default();
        Self {
            name: format!("{}{}", String::from_utf8_lossy(name), stat.unit_number),
            number: stat.device_number,
            device_type: stat.device_type,
            // both wrap; the kernel counts them apart, so that the end can be seen before the start
            queued: stat
                .start_count
                .wrapping_sub(stat.end_count)
                .cast_signed()
                .max(0)
                .cast_unsigned(),
            bytes: stat.bytes,
            operations: stat.operations,
            duration_us: stat.duration.map(Bintime::microseconds),
            busy_us: stat.busy_time.microseconds(),
        }
    }
}

/// The devices in the value of `kern.devstat.all`: a generation number, then one structure for each.
fn devices_in(value: &[u8]) -> io::Result<Vec<Device>> {
    let list = value
        .get(size_of::<libc::c_long>()..)
        .filter(|list| list.len() % size_of::<Devstat>() == 0)
        .ok_or_else(|| io::Error::other(format!("kern.devstat.all has {} bytes", value.len())))?;
    Ok(sysctl::structures_in::<Devstat>(list)
        .map(|stat| Device::new(&stat))
        .collect())
}

/// Whether the kernel's list of devices has the layout that is read here.
pub fn devstat_is_known() -> bool {
    sysctl::number(c"kern.devstat.version") == Some(VERSION)
}

/// All devices that the kernel keeps statistics of.
pub fn devices() -> io::Result<Vec<Device>> {
    devices_in(&sysctl::bytes(c"kern.devstat.all")?)
}

/// A mounted file system.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Mount {
    pub point: PathBuf,
    pub filesystem: String,
    pub read_only: bool,
}

/// The mounted file systems, in the order in which they were mounted.
///
/// No file system is asked for anything, so a server that is gone does not delay it. The numbers about sizes that the
/// kernel has here are those of the last time somebody asked, so they are not given.
pub fn mounts() -> io::Result<Vec<Mount>> {
    const ONE: usize = size_of::<libc::statfs>();
    // SAFETY: with a null buffer it only counts
    let count = unsafe { libc::getfsstat(ptr::null_mut(), 0, libc::MNT_NOWAIT) };
    let mut places = usize::try_from(count).map_err(|_| io::Error::last_os_error())? + 8;
    loop {
        // SAFETY: a structure of numbers and arrays of them, so zeros are a value of it
        let mut all = vec![unsafe { std::mem::zeroed::<libc::statfs>() }; places];
        let size = libc::c_long::try_from(places * ONE).map_err(io::Error::other)?;
        // SAFETY: there is room for `size` bytes
        let filled = unsafe { libc::getfsstat(all.as_mut_ptr(), size, libc::MNT_NOWAIT) };
        let filled = usize::try_from(filled).map_err(|_| io::Error::last_os_error())?;
        // a full buffer may have left some out
        if filled < places {
            all.truncate(filled);
            return Ok(all
                .iter()
                .map(|one| Mount {
                    point: OsStr::from_bytes(&sysctl::text_in(&one.f_mntonname)).into(),
                    filesystem: String::from_utf8_lossy(&sysctl::text_in(&one.f_fstypename))
                        .into_owned(),
                    read_only: one.f_flags & (libc::MNT_RDONLY as u64) != 0,
                })
                .collect());
        }
        places *= 2;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_device_is_read_from_the_list_of_the_kernel() {
        let mut value = vec![0u8; 8 + 2 * 288];
        let put = |value: &mut Vec<u8>, at: usize, bytes: &[u8]| {
            value[8 + 288 + at..][..bytes.len()].copy_from_slice(bytes);
        };
        put(&mut value, 8, &7u32.to_ne_bytes()); // started
        put(&mut value, 12, &5u32.to_ne_bytes()); // ended
        put(&mut value, 44, b"da\0");
        put(&mut value, 60, &3i32.to_ne_bytes()); // unit
        put(&mut value, 64 + 8, &4096u64.to_ne_bytes()); // bytes read
        put(&mut value, 128 + 16, &2i64.to_ne_bytes()); // duration of reads
        put(&mut value, 128 + 24, &(1u64 << 63).to_ne_bytes());
        let devices = devices_in(&value).unwrap();
        assert_eq!(devices.len(), 2);
        let device = &devices[1];
        assert_eq!(device.name, "da3");
        assert_eq!(device.queued, 2);
        assert_eq!(device.bytes[READ], 4096);
        assert_eq!(device.duration_us[READ], 2_500_000);
        // an end that was counted before its start
        put(&mut value, 12, &8u32.to_ne_bytes());
        assert_eq!(devices_in(&value).unwrap()[1].queued, 0);
        assert!(devices_in(&value[..100]).is_err());
        assert!(devices_in(&[]).is_err());
    }

    #[test]
    fn this_system_has_disks_and_a_root() {
        assert!(devstat_is_known());
        assert!(devices().unwrap().iter().any(|d| d.bytes[READ] > 0));
        let root = PathBuf::from("/");
        assert!(mounts().unwrap().iter().any(|m| m.point == root));
    }
}
