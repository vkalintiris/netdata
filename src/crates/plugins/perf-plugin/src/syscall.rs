// SPDX-License-Identifier: GPL-3.0-or-later
//! The real counters. `perf_event_open` and the `ioctl`s of its descriptors have no safe wrapper in `libc` or `nix`,
//! so this module holds all the `unsafe` code of the plugin.

use std::fs::File;
use std::io::{self, Read};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};

use nix::fcntl::{FcntlArg, FdFlag, fcntl};

use crate::events::Spec;
use crate::kernel::{Counter, Kernel, Reading};

/// `struct perf_event_attr` as of its first version, which every kernel accepts by its size. The fields that stay zero
/// ask for plain counting.
#[repr(C)]
#[derive(Default)]
struct Attributes {
    type_id: u32,
    size: u32,
    config: u64,
    sample_period: u64,
    sample_type: u64,
    read_format: u64,
    flags: u64,
    wakeup_events: u32,
    bp_type: u32,
    config1: u64,
}

const FORMAT_TOTAL_TIME_ENABLED: u64 = 1 << 0;
const FORMAT_TOTAL_TIME_RUNNING: u64 = 1 << 1;
const IOC_FLAG_GROUP: libc::c_int = 1;

pub struct Linux;

pub struct Descriptor(File);

impl Kernel for Linux {
    type Counter = Descriptor;

    fn open(
        &mut self,
        spec: Spec,
        cpu: u32,
        leader: Option<&Descriptor>,
    ) -> io::Result<Descriptor> {
        let attributes = Attributes {
            type_id: spec.type_id,
            size: size_of::<Attributes>() as u32,
            config: spec.config,
            read_format: FORMAT_TOTAL_TIME_ENABLED | FORMAT_TOTAL_TIME_RUNNING,
            ..Attributes::default()
        };
        let all_processes: libc::pid_t = -1;
        let group = leader.map_or(-1, |leader| leader.0.as_raw_fd());

        // SAFETY: the kernel reads `size` bytes of `attributes`, which lives across the call. The other arguments are
        // plain numbers.
        let result = unsafe {
            libc::syscall(
                libc::SYS_perf_event_open,
                &attributes as *const Attributes,
                all_processes,
                cpu as libc::c_int,
                group,
                // `PERF_FLAG_FD_CLOEXEC` is refused by kernels before 3.14, so the flag is set afterwards.
                0 as libc::c_ulong,
            )
        };
        if result < 0 {
            return Err(io::Error::last_os_error());
        }

        // SAFETY: the call returned a new descriptor, which nothing else owns.
        let descriptor = unsafe { OwnedFd::from_raw_fd(result as libc::c_int) };
        fcntl(&descriptor, FcntlArg::F_SETFD(FdFlag::FD_CLOEXEC))?;
        Ok(Descriptor(File::from(descriptor)))
    }
}

impl Descriptor {
    /// Enables or disables the whole group of this descriptor. The numbers of the requests differ between processor
    /// architectures, hence no constants.
    fn control_group(&self, request: nix::sys::ioctl::ioctl_num_type) -> io::Result<()> {
        // SAFETY: both requests take a number, not a pointer.
        let result = unsafe { libc::ioctl(self.0.as_raw_fd(), request as _, IOC_FLAG_GROUP) };
        if result == -1 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }
}

impl Counter for Descriptor {
    fn read(&mut self) -> io::Result<Reading> {
        let mut bytes = [0u8; 24];
        // A counter in the error state reads as empty, which `read_exact` turns into an error.
        self.0.read_exact(&mut bytes)?;

        let (words, _) = bytes.as_chunks::<8>();
        let [value, time_enabled, time_running] = words else {
            return Err(io::ErrorKind::InvalidData.into());
        };
        Ok(Reading {
            value: u64::from_ne_bytes(*value),
            time_enabled: u64::from_ne_bytes(*time_enabled),
            time_running: u64::from_ne_bytes(*time_running),
        })
    }

    fn restart_group(&self) -> io::Result<()> {
        self.control_group(nix::request_code_none!(b'$', 1))?;
        self.control_group(nix::request_code_none!(b'$', 0))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_attributes_have_the_size_of_the_first_version() {
        assert_eq!(size_of::<Attributes>(), 64);
    }
}
