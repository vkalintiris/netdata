// SPDX-License-Identifier: GPL-3.0-or-later
//! What a command inherits of the caller's resource limits.

use nix::sys::resource::{RLIM_INFINITY, Resource, rlim_t, setrlimit};

const MIB: rlim_t = 1024 * 1024;

/// The limits that decide whether a program can do its work, with the soft and the hard value that a command of root
/// gets. No limit, but for these: no core dumps; the usual size of a stack; and
/// the usual numbers of open files.
const LIMITS: [(Resource, rlim_t, rlim_t); 7] = [
    (Resource::RLIMIT_CPU, RLIM_INFINITY, RLIM_INFINITY),
    (Resource::RLIMIT_FSIZE, RLIM_INFINITY, RLIM_INFINITY),
    (ADDRESS_SPACE, RLIM_INFINITY, RLIM_INFINITY),
    (Resource::RLIMIT_DATA, RLIM_INFINITY, RLIM_INFINITY),
    (Resource::RLIMIT_STACK, 8 * MIB, 8 * MIB),
    (Resource::RLIMIT_CORE, 0, 0),
    (Resource::RLIMIT_NOFILE, 1024, 4096),
];

#[cfg(not(target_os = "freebsd"))]
const ADDRESS_SPACE: Resource = Resource::RLIMIT_AS;
#[cfg(target_os = "freebsd")]
const ADDRESS_SPACE: Resource = Resource::RLIMIT_VMEM;

/// Replaces the limits of the caller. To raise a hard limit takes root, in a container also CAP_SYS_RESOURCE.
pub fn set_fixed() -> nix::Result<()> {
    for (resource, soft, hard) in LIMITS {
        setrlimit(resource, soft, hard)?;
    }
    Ok(())
}
