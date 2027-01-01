// SPDX-License-Identifier: GPL-3.0-or-later
//! What the headers of macOS declare and `libc` does not. Each has the header that it is from.

use std::ffi::{c_int, c_uint, c_void};

/// `mach/task_info.h`: the flavour of [`TaskVmInfo`].
pub const TASK_VM_INFO: c_uint = 22;

/// `mach/task_info.h`: `task_vm_info` up to its first revision, in bytes. The kernel fills as much as it is asked for.
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct TaskVmInfo {
    pub virtual_size: u64,
    pub region_count: i32,
    pub page_size: i32,
    pub resident_size: u64,
    pub resident_size_peak: u64,
    pub device: u64,
    pub device_peak: u64,
    /// Of no file.
    pub internal: u64,
    pub internal_peak: u64,
    /// Of files.
    pub external: u64,
    pub external_peak: u64,
    pub reusable: u64,
    pub reusable_peak: u64,
    pub purgeable_volatile_pmap: u64,
    pub purgeable_volatile_resident: u64,
    pub purgeable_volatile_virtual: u64,
    pub compressed: u64,
    pub compressed_peak: u64,
    pub compressed_lifetime: u64,
    pub phys_footprint: u64,
}

/// `mach-o/loader.h`: the command with the id of a build.
pub const LC_UUID: u32 = 0x1b;

/// `mach-o/loader.h`: `uuid_command`.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct UuidCommand {
    pub cmd: u32,
    pub cmdsize: u32,
    pub uuid: [u8; 16],
}

/// `mach-o/loader.h`: the library is in the cache that all programs share.
pub const MH_DYLIB_IN_CACHE: u32 = 0x8000_0000;

/// `sys/acl.h`.
pub type Acl = *mut c_void;
pub type AclEntry = *mut c_void;
pub const ACL_TYPE_EXTENDED: c_int = 0x100;
pub const ACL_FIRST_ENTRY: c_int = 0;
pub const ACL_NEXT_ENTRY: c_int = -1;
pub const ACL_EXTENDED_DENY: c_int = 2;

unsafe extern "C" {
    /// `mach/mach_port.h`.
    pub fn mach_port_deallocate(task: libc::mach_port_t, name: libc::mach_port_t) -> c_int;

    // `sys/acl.h`
    pub fn acl_get_fd_np(fd: c_int, kind: c_int) -> Acl;
    pub fn acl_get_entry(acl: Acl, which: c_int, entry: *mut AclEntry) -> c_int;
    pub fn acl_get_tag_type(entry: AclEntry, tag: *mut c_int) -> c_int;
    pub fn acl_free(object: *mut c_void) -> c_int;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn structures_have_the_sizes_of_the_headers() {
        // TASK_VM_INFO_REV1_COUNT numbers of 32 bits
        assert_eq!(size_of::<TaskVmInfo>(), 152);
        assert_eq!(size_of::<UuidCommand>(), 24);
    }
}
