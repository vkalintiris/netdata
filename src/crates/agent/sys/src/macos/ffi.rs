// SPDX-License-Identifier: GPL-3.0-or-later
//! What the headers of macOS declare and `libc` does not. Each has the header that it is from.

use std::ffi::{c_char, c_int, c_uint, c_void};

use super::sysctl::kernel_structures;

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

/// `sys/sysctl.h`: `kinfo_proc`, with names only for what is used.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct KinfoProc {
    pub started: libc::timeval,
    _flags: [u8; 20],
    pub state: u8,
    _1: [u8; 3],
    pub pid: c_int,
    _2: [u8; 199],
    pub name: [c_char; 17],
    _3: [u8; 160],
    pub uid: libc::uid_t,
    _4: [u8; 4],
    /// The first group is the effective one.
    pub gid: libc::gid_t,
    _5: [u8; 128],
    pub parent: c_int,
    _6: [u8; 84],
}

// `sys/proc_info.h`, for `proc_pidfdinfo()`
pub const PROC_PIDFDVNODEINFO: c_int = 1;
pub const PROC_PIDFDSOCKETINFO: c_int = 3;
pub const PROC_PIDFDPIPEINFO: c_int = 6;

/// `sys/proc_info.h`: `vnode_fdinfo`.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct VnodeFdInfo {
    _file: [u8; 24],
    pub vnode: libc::vnode_info,
}

/// `sys/proc_info.h`: `pipe_fdinfo`.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct PipeFdInfo {
    _file: [u8; 24],
    _stat: libc::vinfo_stat,
    pub handle: u64,
    _rest: [u8; 16],
}

/// `sys/proc_info.h`: `socket_fdinfo`, with a name only for what is used.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct SocketFdInfo {
    _file: [u8; 24],
    _stat: libc::vinfo_stat,
    pub handle: u64,
    _rest: [u8; 624],
}

kernel_structures!(KinfoProc, VnodeFdInfo, PipeFdInfo, SocketFdInfo);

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
    use std::mem::offset_of;

    use super::*;

    #[test]
    fn structures_have_the_sizes_of_the_headers() {
        // TASK_VM_INFO_REV1_COUNT numbers of 32 bits
        assert_eq!(size_of::<TaskVmInfo>(), 152);
        assert_eq!(size_of::<UuidCommand>(), 24);

        assert_eq!(size_of::<KinfoProc>(), 648);
        assert_eq!(offset_of!(KinfoProc, state), 36);
        assert_eq!(offset_of!(KinfoProc, pid), 40);
        assert_eq!(offset_of!(KinfoProc, name), 243);
        assert_eq!(offset_of!(KinfoProc, uid), 420);
        assert_eq!(offset_of!(KinfoProc, gid), 428);
        assert_eq!(offset_of!(KinfoProc, parent), 560);

        assert_eq!(size_of::<VnodeFdInfo>(), 176);
        assert_eq!(size_of::<PipeFdInfo>(), 184);
        assert_eq!(size_of::<SocketFdInfo>(), 792);
        assert_eq!(offset_of!(PipeFdInfo, handle), 160);
        assert_eq!(offset_of!(SocketFdInfo, handle), 160);
    }
}
