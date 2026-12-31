// SPDX-License-Identifier: GPL-3.0-or-later
//! What the collectors of memory, swap, processors, load and interrupts read from the kernel.

use std::ffi::{CStr, c_int};
use std::io;

use super::sysctl::{self, kernel_structures};

/// A counter or size of 32 or 64 bits.
pub fn counter(name: &CStr) -> io::Result<u64> {
    sysctl::number(name).ok_or_else(|| io::Error::other(format!("cannot read the number {name:?}")))
}

/// `vm.loadavg`: `struct loadavg`.
#[repr(C)]
struct LoadAverage {
    load: [u32; 3],
    scale: libc::c_long,
}

/// The load of the last 1, 5 and 15 minutes.
pub fn load_average() -> io::Result<[f64; 3]> {
    let average: LoadAverage = sysctl::structure(c"vm.loadavg")?;
    if average.scale <= 0 {
        return Err(io::Error::other("vm.loadavg has no scale"));
    }
    Ok(average
        .load
        .map(|one| f64::from(one) / average.scale as f64))
}

/// `vm.vmtotal`: `struct vmtotal`. Sizes are in pages. The threads are counted in 16 bits, without a sign here, so that
/// more than 32767 of them are still right.
#[repr(C)]
pub struct VmTotal {
    pub virtual_pages: u64,
    pub active_virtual_pages: u64,
    pub resident_pages: u64,
    pub active_resident_pages: u64,
    pub shared_virtual_pages: u64,
    pub active_shared_virtual_pages: u64,
    pub shared_resident_pages: u64,
    pub active_shared_resident_pages: u64,
    pub free_pages: u64,
    pub runnable: u16,
    pub disk_wait: u16,
    pub page_wait: u16,
    pub sleeping: u16,
    pub swapped: u16,
    padding: [u16; 3],
}

pub fn vmtotal() -> io::Result<VmTotal> {
    sysctl::structure(c"vm.vmtotal")
}

/// An entry of `vm.swap_info`: `struct xswdev`.
#[repr(C)]
struct XswDev {
    version: u32,
    device: u64,
    flags: c_int,
    blocks: c_int,
    used: c_int,
}

const XSWDEV_VERSION: u32 = 2;

/// One device for swapping, in pages.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SwapDevice {
    pub pages: u64,
    pub used_pages: u64,
}

/// The numbers of the name `vm.swap_info`. The number of a device follows them.
pub struct SwapDevices([c_int; 2]);

impl SwapDevices {
    pub fn new() -> io::Result<Self> {
        let mut numbers = [0; 2];
        let mut count = numbers.len();
        // SAFETY: the name ends in zero, and `numbers` has room for `count` numbers
        let done = unsafe {
            libc::sysctlnametomib(c"vm.swap_info".as_ptr(), numbers.as_mut_ptr(), &mut count)
        };
        if done != 0 {
            return Err(io::Error::last_os_error());
        }
        if count != numbers.len() {
            return Err(io::Error::other("vm.swap_info has an unexpected name"));
        }
        Ok(Self(numbers))
    }

    /// The devices that are in use now.
    pub fn read(&self) -> io::Result<Vec<SwapDevice>> {
        let [first, second] = self.0;
        let mut devices = Vec::new();
        for index in 0.. {
            let value = match sysctl::bytes_of(&[first, second, index]) {
                Ok(value) => value,
                Err(error) if error.kind() == io::ErrorKind::NotFound => break,
                Err(error) => return Err(error),
            };
            let entry: Option<XswDev> = sysctl::structures_in(&value).next();
            let entry = entry
                .filter(|entry| entry.version == XSWDEV_VERSION)
                .ok_or_else(|| io::Error::other("vm.swap_info has an unknown layout"))?;
            devices.push(SwapDevice {
                pages: u64::try_from(entry.blocks).unwrap_or(0),
                used_pages: u64::try_from(entry.used).unwrap_or(0),
            });
        }
        Ok(devices)
    }
}

/// The states of the time of a processor: user, nice, system, interrupt, idle.
pub type CpuTimes = [u64; 5];

/// `kern.cp_time`: all processors together.
pub fn cpu_times() -> io::Result<CpuTimes> {
    let value = sysctl::numbers(c"kern.cp_time")?;
    CpuTimes::try_from(value).map_err(|_| io::Error::other("kern.cp_time has not 5 states"))
}

/// `kern.cp_times`: each processor by its number, None for a number that no processor has.
pub fn processors() -> io::Result<Vec<Option<CpuTimes>>> {
    Ok(split_cpu_times(&sysctl::numbers(c"kern.cp_times")?))
}

/// The kernel gives zeros for a number without a processor, up to the highest number there is.
fn split_cpu_times(values: &[u64]) -> Vec<Option<CpuTimes>> {
    let (processors, _) = values.as_chunks::<5>();
    processors
        .iter()
        .map(|times| times.iter().any(|time| *time != 0).then_some(*times))
        .collect()
}

/// An entry of `net.isr.workstream`: `struct sysctl_netisr_workstream`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct NetisrWorkstream {
    /// The length of the structure.
    pub version: u32,
    pub flags: u32,
    pub id: u32,
    pub cpu: u32,
    pub spare: [u32; 12],
}

/// An entry of `net.isr.work`, one for each workstream and protocol: `struct sysctl_netisr_work`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct NetisrWork {
    /// The length of the structure.
    pub version: u32,
    pub workstream: u32,
    pub protocol: u32,
    pub length: u32,
    pub watermark: u32,
    pub spare: [u32; 3],
    pub dispatched: u64,
    pub hybrid_dispatched: u64,
    pub queue_drops: u64,
    pub queued: u64,
    pub handled: u64,
    pub more_spare: [u64; 7],
}

const _: () = {
    assert!(size_of::<LoadAverage>() == 24);
    assert!(size_of::<VmTotal>() == 88);
    assert!(size_of::<XswDev>() == 32);
    assert!(size_of::<NetisrWorkstream>() == 64);
    assert!(size_of::<NetisrWork>() == 128);
};

kernel_structures!(LoadAverage, VmTotal, XswDev, NetisrWorkstream, NetisrWork);

/// The entries of one of the lists of `net.isr`.
fn netisr<T: sysctl::KernelStructure>(name: &CStr, version: fn(&T) -> u32) -> io::Result<Vec<T>> {
    let entries: Vec<T> = sysctl::structures_in(&sysctl::bytes(name)?).collect();
    if entries
        .iter()
        .any(|e| version(e) as usize != size_of::<T>())
    {
        return Err(io::Error::other(format!("{name:?} has an unknown layout")));
    }
    Ok(entries)
}

pub fn netisr_workstreams() -> io::Result<Vec<NetisrWorkstream>> {
    netisr(c"net.isr.workstream", |w: &NetisrWorkstream| w.version)
}

pub fn netisr_work() -> io::Result<Vec<NetisrWork>> {
    netisr(c"net.isr.work", |w: &NetisrWork| w.version)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_number_without_a_processor_has_none() {
        let times = split_cpu_times(&[1, 0, 2, 0, 9, 0, 0, 0, 0, 0, 0, 0, 0, 0, 7]);
        assert_eq!(times, [Some([1, 0, 2, 0, 9]), None, Some([0, 0, 0, 0, 7])]);
    }

    #[test]
    fn the_kernel_answers() {
        assert!(load_average().is_ok_and(|load| load.iter().all(|l| *l >= 0.0)));
        assert!(vmtotal().is_ok_and(|total| total.resident_pages > 0));
        let swap = SwapDevices::new().and_then(|swap| swap.read());
        assert!(swap.is_ok_and(|devices| devices.iter().all(|d| d.used_pages <= d.pages)));
        let cpus = processors().map(|all| all.iter().flatten().count());
        assert_eq!(cpus.ok().map(|n| n as u64), counter(c"kern.smp.cpus").ok());
        assert!(cpu_times().is_ok());
        assert!(netisr_workstreams().is_ok_and(|streams| !streams.is_empty()));
        assert!(netisr_work().is_ok_and(|work| !work.is_empty()));
    }
}
